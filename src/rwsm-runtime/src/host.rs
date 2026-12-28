//! What this PC offers: WHPX, its GPU, memory and storage.
use crate::win;
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows::Win32::Graphics::Dxgi::*;
use windows_sys::core::{s, w, HRESULT};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LoadLibraryW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

const MIB: u64 = 1 << 20;

/// Which check found that WHPX can't run a VM.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WhpxProblem { Arm64, Dll, Hypervisor, Partition }

#[derive(Default)]
pub struct Whpx {
    pub dll: bool,
    pub hypervisor: bool,
    pub partition: bool,
    pub features: u64,
    pub vm_exits: u64,
    pub problem: Option<WhpxProblem>,
    pub detail: String,
}

struct Library(HMODULE);
impl Drop for Library { fn drop(&mut self) { unsafe { FreeLibrary(self.0); } } }

/// The function with this name, as the type the variable has.
macro_rules! function {
    ($library:expr, $name:literal) => { unsafe { GetProcAddress($library.0, s!($name)).map(|f| std::mem::transmute(f)) } };
}

/// Whether Windows can run a VM. `create_vm` also makes one, which is the only sure sign.
pub fn probe_whpx(create_vm: bool) -> Whpx {
    let mut found = Whpx::default();
    if let Err((problem, detail)) = check_whpx(&mut found, create_vm) { (found.problem, found.detail) = (Some(problem), detail); }
    found
}

fn check_whpx(found: &mut Whpx, create_vm: bool) -> Result<(), (WhpxProblem, String)> {
    use WhpxProblem::*;
    // Loaded here and never linked: on Windows on ARM the system's copy is ARM64 only, and an x64
    // program that links it doesn't start. ARM64 PCs run macOS on QEMU's TCG instead.
    if is_arm64() { return Err((Arm64, "Windows on ARM: the runtime is emulated (QEMU TCG), WHPX is not used.".into())); }
    let dll = unsafe { LoadLibraryExW(w!("WinHvPlatform.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if dll.is_null() { return Err((Dll, "WinHvPlatform.dll not found. Enable Windows Hypervisor Platform.".into())); }
    let dll = Library(dll);
    type Partition = *mut c_void;
    let capability: Option<unsafe extern "system" fn(i32, *mut c_void, u32, *mut u32) -> HRESULT> = function!(dll, "WHvGetCapability");
    let create: Option<unsafe extern "system" fn(*mut Partition) -> HRESULT> = function!(dll, "WHvCreatePartition");
    let set: Option<unsafe extern "system" fn(Partition, i32, *const c_void, u32) -> HRESULT> = function!(dll, "WHvSetPartitionProperty");
    let setup: Option<unsafe extern "system" fn(Partition) -> HRESULT> = function!(dll, "WHvSetupPartition");
    let create_cpu: Option<unsafe extern "system" fn(Partition, u32, u32) -> HRESULT> = function!(dll, "WHvCreateVirtualProcessor");
    let delete_cpu: Option<unsafe extern "system" fn(Partition, u32) -> HRESULT> = function!(dll, "WHvDeleteVirtualProcessor");
    let delete: Option<unsafe extern "system" fn(Partition) -> HRESULT> = function!(dll, "WHvDeletePartition");
    let (Some(capability), Some(create), Some(set), Some(setup), Some(create_cpu), Some(delete_cpu), Some(delete)) =
        (capability, create, set, setup, create_cpu, delete_cpu, delete) else {
        return Err((Dll, "WinHvPlatform.dll is missing WHPX functions. Install the latest Windows updates.".into()));
    };
    found.dll = true;

    let ask = |code| unsafe {
        let mut value: WHV_CAPABILITY = std::mem::zeroed();
        let hr = capability(code, (&raw mut value).cast(), size_of::<WHV_CAPABILITY>() as u32, &mut 0);
        (hr, if hr >= 0 { (&raw const value).cast::<u64>().read_unaligned() } else { 0 })
    };
    let (hr, present) = ask(WHvCapabilityCodeHypervisorPresent);
    if present as u32 == 0 { return Err((Hypervisor, format!("WHvGetCapability(HypervisorPresent) failed or false (hr={hr:#x})"))); }
    found.hypervisor = true;
    found.features = ask(WHvCapabilityCodeFeatures).1;
    found.vm_exits = ask(WHvCapabilityCodeExtendedVmExits).1;
    if !create_vm { return Ok(()); }

    let ok = |step: &str, hr: HRESULT| if hr >= 0 { Ok(()) } else { Err((Partition, format!("{step} failed (hr={hr:#x})"))) };
    unsafe {
        let mut vm = null_mut();
        ok("WHvCreatePartition", create(&mut vm))?;
        let mut one: WHV_PARTITION_PROPERTY = std::mem::zeroed();
        one.ProcessorCount = 1;
        let result = ok("WHvSetPartitionProperty(ProcessorCount)", set(vm, WHvPartitionPropertyCodeProcessorCount, (&raw const one).cast(), size_of_val(&one) as u32))
            .and_then(|_| ok("WHvSetupPartition", setup(vm)))
            .and_then(|_| ok("WHvCreateVirtualProcessor", create_cpu(vm, 0, 0)));
        found.partition = result.is_ok();
        if found.partition { delete_cpu(vm, 0); }
        delete(vm);
        result
    }
}

/// Windows on an ARM64 CPU, which runs RWSM's x64 programs under emulation.
pub fn is_arm64() -> bool {
    let (mut process, mut native) = (0, 0);
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) != 0 && native == IMAGE_FILE_MACHINE_ARM64 }
}

/// Whether macOS runs on QEMU's TCG and not on WHPX, several times slower: on ARM64 PCs, whose
/// hypervisor can't run x86-64, and where REIMS_ACCEL=tcg asks for it.
pub fn runtime_emulated() -> bool { is_arm64() || std::env::var("REIMS_ACCEL").is_ok_and(|v| v.eq_ignore_ascii_case("tcg")) }

/// What to tell the user when Windows can't run a VM; None when it can.
pub fn whpx_unavailable_message(whpx: &Whpx) -> Option<String> {
    if whpx.hypervisor && whpx.partition { return None; }
    Some(match whpx.problem {
        Some(WhpxProblem::Dll) => "Windows Hypervisor Platform is turned off. Turn on \"Windows Hypervisor Platform\" and \"Virtual Machine Platform\" \
            in Windows Features (Turn Windows features on or off), then restart Windows.".into(),
        Some(WhpxProblem::Hypervisor) => "Windows Hypervisor Platform is installed, but the Windows hypervisor isn't running. Turn on CPU virtualization in \
            BIOS/UEFI: on AMD PCs it is called \"SVM Mode\" or \"AMD-V\" and is often off by default; on Intel PCs \"Intel \
            Virtualization Technology\" or \"VT-x\". If it is already on, open Command Prompt as administrator, run \
            \"bcdedit /set hypervisorlaunchtype auto\" and restart Windows.".into(),
        _ => format!("Windows Hypervisor Platform is on, but Windows refused to create a virtual machine ({}). Restart Windows and try \
            again; if it keeps failing, install the latest Windows updates and update or close other virtualization software (older \
            VirtualBox or VMware, Android emulators).", whpx.detail),
    })
}

#[derive(Default, Clone)]
pub struct Gpu {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vram: u64,
    pub discrete: bool,
    /// The version of Vulkan, when there is a device that has it.
    pub vulkan: Option<(u32, u32, u32)>,
    /// Vulkan's device, which reims-vgpu uses, is an integrated GPU.
    pub vulkan_integrated: bool,
    pub external_memory: bool,
    pub external_semaphore: bool,
}

pub fn probe_gpu() -> Gpu {
    let mut gpu = Gpu::default();
    if let Some(d) = fastest_adapter() {
        gpu.name = win::from_wide(&d.Description);
        (gpu.vendor_id, gpu.device_id, gpu.vram) = (d.VendorId, d.DeviceId, d.DedicatedVideoMemory as u64);
        gpu.discrete = gpu.vram >= 1024 * MIB;
    }
    probe_vulkan(&mut gpu);
    gpu
}

fn fastest_adapter() -> Option<DXGI_ADAPTER_DESC1> {
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().ok()?;
        (0..).map_while(|i| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok())
            .filter_map(|a| a.GetDesc1().ok())
            .find(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
    }
}

// The little of Vulkan that is needed to ask for its version, without its SDK.
#[repr(C)]
struct VkApplicationInfo { kind: u32, next: *const c_void, app: *const c_char, app_version: u32, engine: *const c_char, engine_version: u32, api: u32 }
#[repr(C)]
struct VkInstanceCreateInfo {
    kind: u32, next: *const c_void, flags: u32, app: *const VkApplicationInfo,
    layers: u32, layer_names: *const c_void, extensions: u32, extension_names: *const c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct VkPhysicalDeviceProperties {
    api: u32, driver: u32, vendor: u32, device: u32, kind: u32, name: [c_char; 256], cache: [u8; 16],
    limits: [u64; 128],   // larger than Vulkan's own, which grows
}
#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtensionProperties { name: [c_char; 256], version: u32 }

fn probe_vulkan(gpu: &mut Gpu) {
    let dll = unsafe { LoadLibraryW(w!("vulkan-1.dll")) };
    if dll.is_null() { return; }
    let dll = Library(dll);
    type Vk = *mut c_void;
    let create: Option<unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut Vk) -> i32> = function!(dll, "vkCreateInstance");
    let destroy: Option<unsafe extern "system" fn(Vk, *const c_void)> = function!(dll, "vkDestroyInstance");
    let devices: Option<unsafe extern "system" fn(Vk, *mut u32, *mut Vk) -> i32> = function!(dll, "vkEnumeratePhysicalDevices");
    let properties: Option<unsafe extern "system" fn(Vk, *mut VkPhysicalDeviceProperties)> = function!(dll, "vkGetPhysicalDeviceProperties");
    let extensions: Option<unsafe extern "system" fn(Vk, *const c_char, *mut u32, *mut VkExtensionProperties) -> i32> = function!(dll, "vkEnumerateDeviceExtensionProperties");
    let (Some(create), Some(destroy), Some(devices), Some(properties), Some(extensions)) = (create, destroy, devices, properties, extensions) else { return };
    // Two-device laptops (AMD and NVIDIA) answer even the count with VK_INCOMPLETE (5). It still
    // holds the count, and taking it for "no Vulkan" stopped setup at 1 %.
    let listed = |result| result == 0 || result == 5;
    unsafe {
        let app = VkApplicationInfo { kind: 0, next: null(), app: c"RWSM".as_ptr(), app_version: 1, engine: c"RWSM".as_ptr(), engine_version: 1, api: 1 << 22 | 3 << 12 };
        let info = VkInstanceCreateInfo { kind: 1, next: null(), flags: 0, app: &app, layers: 0, layer_names: null(), extensions: 0, extension_names: null() };
        let mut instance = null_mut();
        if create(&info, null(), &mut instance) != 0 || instance.is_null() { return; }
        let mut count = 0;
        let mut found = Vec::new();
        if listed(devices(instance, &mut count, null_mut())) {
            found.resize(count as usize, null_mut());
            if !listed(devices(instance, &mut count, found.as_mut_ptr())) { count = 0; }
            found.truncate(count as usize);
        }
        let mut found: Vec<_> = found.into_iter().map(|d| {
            let mut p: VkPhysicalDeviceProperties = std::mem::zeroed();
            properties(d, &mut p);
            (d, p)
        }).collect();
        found.sort_by_key(|(_, p)| p.kind != 2);   // the first discrete GPU, or else the first of all
        if let Some((device, p)) = found.first() {
            gpu.vulkan = Some((p.api >> 22 & 0x7f, p.api >> 12 & 0x3ff, p.api & 0xfff));
            gpu.vulkan_integrated = p.kind == 1;
            if gpu.name.is_empty() {
                gpu.name = CStr::from_ptr(p.name.as_ptr()).to_string_lossy().into_owned();
                (gpu.vendor_id, gpu.device_id) = (p.vendor, p.device);
            }
            let mut count = 0;
            if extensions(*device, null(), &mut count, null_mut()) == 0 {
                let mut list = vec![std::mem::zeroed::<VkExtensionProperties>(); count as usize];
                if count > 0 && extensions(*device, null(), &mut count, list.as_mut_ptr()) == 0 {
                    let has = |name: &CStr| list.iter().any(|e| CStr::from_ptr(e.name.as_ptr()) == name);
                    gpu.external_memory = has(c"VK_KHR_external_memory_win32");
                    gpu.external_semaphore = has(c"VK_KHR_external_semaphore_win32");
                }
            }
        }
        destroy(instance, null());
    }
}

/// Installed and free memory, in bytes.
pub fn memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 { return (0, 0); }
    (m.ullTotalPhys, m.ullAvailPhys)
}

/// What Windows still lets programs commit (free memory and the paging file), in bytes.
pub fn commit_available() -> u64 {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 { u64::MAX } else { m.ullAvailPageFile }
}

/// The virtual machine product Windows itself runs in, by the firmware's names. The hypervisor bit of
/// CPUID doesn't say: Windows with Hyper-V or VBS sets it on real PCs too.
pub fn virtual_machine() -> Option<&'static str> {
    const PRODUCTS: [(&str, &str); 11] = [("VMware", "VMware"), ("VirtualBox", "VirtualBox"), ("innotek", "VirtualBox"), ("Virtual Machine", "Hyper-V"),
        ("QEMU", "QEMU/KVM"), ("KVM", "QEMU/KVM"), ("Parallels", "Parallels"), ("Xen", "Xen"), ("Amazon EC2", "Amazon EC2"),
        ("Google Compute Engine", "Google Cloud"), ("BHYVE", "bhyve")];
    let id = ["SystemManufacturer", "SystemProductName", "BIOSVendor"]
        .map(|name| win::reg_string(HKEY_LOCAL_MACHINE, "HARDWARE\\DESCRIPTION\\System\\BIOS", name).unwrap_or_default()).join(" | ");
    PRODUCTS.iter().find(|(mark, _)| id.contains(mark)).map(|&(_, product)| product)
}

/// What is free for this user where this folder is, and the drive's size, in bytes. None when it can't be read.
pub fn disk_space(folder: &Path) -> Option<(u64, u64)> {
    let (mut free, mut size) = (0, 0);
    (unsafe { GetDiskFreeSpaceExW(win::wide(folder).as_ptr(), &mut free, &mut size, null_mut()) } != 0).then_some((free, size))
}

/// The whole report, for `rwsm doctor` and /api/doctor, and whether macOS can run here.
pub fn report(root: &Path) -> (Value, bool) {
    let windows = |name| win::reg_string(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", name);
    let cpu = win::reg_string(HKEY_LOCAL_MACHINE, "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString");
    let mut system = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut system); }
    let (total, available) = memory();
    let whpx = probe_whpx(true);
    let gpu = probe_gpu();
    let (major, minor, patch) = gpu.vulkan.unwrap_or_default();
    let report = json!({
        "os_version": format!("{} (Build {})", windows("ProductName").unwrap_or("Windows 11".into()), windows("CurrentBuildNumber").unwrap_or("unknown".into())),
        "cpu_name": cpu.unwrap_or("Unknown x86_64 CPU".into()),
        "logical_cpus": system.dwNumberOfProcessors,
        "total_ram_mb": total / MIB,
        "avail_ram_mb": available / MIB,
        "rwsm_root": root.to_string_lossy(),
        "storage_free_gb": disk_space(root).map_or(0, |(free, _)| free) / (1024 * MIB),
        "whpx": {
            "dll_present": whpx.dll,
            "hypervisor_present": whpx.hypervisor,
            "partition_create_verified": whpx.partition,
            "features_mask": whpx.features,
            "extended_vm_exits_mask": whpx.vm_exits,
            "error_detail": whpx.detail,
        },
        "gpu": {
            "name": gpu.name,
            "vendor_id": gpu.vendor_id,
            "device_id": gpu.device_id,
            "dedicated_vram_mb": gpu.vram / MIB,
            "is_discrete": gpu.discrete,
            "vulkan_supported": gpu.vulkan.is_some(),
            "vulkan_api": format!("{major}.{minor}.{patch}"),
            "ext_external_memory_win32": gpu.external_memory,
            "ext_external_semaphore_win32": gpu.external_semaphore,
        },
    });
    (report, whpx.partition && gpu.vulkan.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a PC that can run macOS, so CI's machines skip it.
    #[test]
    #[ignore = "needs WHPX and a Vulkan GPU"]
    fn this_pc_can_run_macos() {
        let (report, ready) = report(Path::new("C:\\"));
        assert!(ready, "{report:#}");
        assert!(report["gpu"]["dedicated_vram_mb"].as_u64().unwrap() > 0);
        assert!(whpx_unavailable_message(&probe_whpx(true)).is_none());
    }

    #[test]
    fn says_what_to_turn_on() {
        let whpx = |problem| Whpx { problem: Some(problem), detail: "hr=0x1".into(), ..Default::default() };
        assert!(whpx_unavailable_message(&whpx(WhpxProblem::Dll)).unwrap().contains("Windows Features"));
        assert!(whpx_unavailable_message(&whpx(WhpxProblem::Hypervisor)).unwrap().contains("SVM Mode"));
        assert!(whpx_unavailable_message(&whpx(WhpxProblem::Partition)).unwrap().contains("(hr=0x1)"));
    }
}
