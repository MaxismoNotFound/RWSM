//! What RWSM runs on, the report users save for support, and a log line and dump when the service itself fails.
use crate::{graphics, host, log, opencore, paths, qmp, reims, runtime, shell, storage, win, VERSION};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;
use windows::Win32::UI::Shell::FOLDERID_Desktop;
use windows_sys::Win32::System::Diagnostics::Debug::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMOUSEBUTTONS, SM_SWAPBUTTON};

const MIB: u64 = 1 << 20;

fn windows(name: &str) -> String { win::reg_string(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", name).unwrap_or_default() }

/// Windows' update within its build, 26300.<this>.
fn windows_update() -> u32 {
    let (mut n, mut size) = (0u32, 4u32);
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, win::wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").as_ptr(), win::wide("UBR").as_ptr(),
        RRF_RT_REG_DWORD, std::ptr::null_mut(), (&raw mut n).cast(), &mut size); }
    n
}

/// The PC, RWSM and its runtime, for logs\system.txt, the main log and reports.
pub fn summary(root: &Path) -> String {
    let mut r = String::new();
    let mut line = |text: String| { let _ = writeln!(r, "{text}"); };
    let there = |name| paths::config(root, name).exists();
    line(format!("RWSM {VERSION}"));
    line(format!("RWSM folder: {}", root.display()));
    line(format!("Windows: {} {}, build {}.{}, {}", windows("ProductName"), windows("DisplayVersion"), windows("CurrentBuildNumber"), windows_update(),
        if host::is_arm64() { "ARM64" } else { "x64" }));
    line(format!("Windows in a virtual machine: {}", host::virtual_machine().unwrap_or("no")));
    // AMD and older Intel processors start macOS differently.
    let cpu = |name| win::reg_string(HKEY_LOCAL_MACHINE, "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", name).unwrap_or_default();
    line(format!("CPU: {} / {} / {} logical processors", cpu("VendorIdentifier"), cpu("ProcessorNameString").trim(), unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }));
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut memory); }
    line(format!("Memory: {} MiB, {} MiB free; commit {} of {} MiB available", memory.ullTotalPhys / MIB, memory.ullAvailPhys / MIB,
        memory.ullAvailPageFile / MIB, memory.ullTotalPageFile / MIB));
    let gpu = host::probe_gpu();
    line(format!("GPU: {} [{:04x}:{:04x}], {} MiB, {}{}", if gpu.name.is_empty() { "(none found)" } else { &gpu.name }, gpu.vendor_id, gpu.device_id, gpu.vram / MIB,
        gpu.vulkan.map_or("no Vulkan".into(), |(a, b, c)| format!("Vulkan {a}.{b}.{c}")),
        if gpu.vulkan_integrated { ", integrated" } else if gpu.discrete { ", discrete" } else { "" }));
    let whpx = host::probe_whpx(false);
    line(format!("Windows Hypervisor Platform: {}, hypervisor {}{}", if whpx.dll { "installed" } else { "missing" },
        if whpx.hypervisor { "running" } else { "not running" }, if whpx.detail.is_empty() { String::new() } else { format!(" ({})", whpx.detail) }));
    let place = storage::location(root);
    let drive = storage::drive_of(&place);
    let free = host::disk_space(if place.exists() { &place } else { root }).map_or("?".into(), |(free, _)| (free >> 30).to_string());
    line(format!("Runtime storage: {} ({drive} {} {}, {free} GB free)", place.display(), storage::volume(root).map_or("?".into(), |v| v.1), storage::drive_kind(&drive)));
    let vm = reims::vm_dir(root, runtime::VM);
    let toml = opencore::vm_toml(&vm);
    line(format!("Runtime: {}{}", if toml.is_empty() { "not created" } else if there("runtime-ready.json") { "set up" } else { "setup not finished" },
        if paths::setup_running(root) { ", setup running" } else { "" }));
    if toml.is_empty() { return r; }
    let set = |table, key| graphics::toml_value(&toml, table, key).unwrap_or("").trim_matches('"');
    line(format!("  {} CPUs, {} MiB, graphics {}, screen {}, OpenCore {} ({}), SSH port {}, disk {}", set("", "cpus"), set("", "memory_mib"), graphics::mode(&toml),
        set("display", "resolution"), opencore::image(&toml), set("q35", "opencore_format"), crate::ssh::port(root), set("q35", "disk_controller")));
    let mac = paths::saved(root, "macos27.json");
    line(format!("  macOS: {}{}{}", mac["version"].as_str().unwrap_or("version not checked yet"),
        if mac["macos27"] == true { if mac["has26"] == true { " (macOS 27, macOS 26 kept)" } else { " (macOS 27, macOS 26 removed)" } } else { "" },
        if opencore::starts_26(&vm) { ", started as macOS 26" } else { "" }));
    let text = |file, key: &str| paths::saved(root, file)[key].as_str().filter(|t| !t.is_empty()).map(String::from);
    if let Some(step) = text("macos27-build.json", "step") {
        line(format!("  macOS 27 build: {step} {} {}", text("macos27-build.json", "state").unwrap_or_default(), text("macos27-build.json", "error").unwrap_or_default()));
    }
    if let Some(why) = text("graphics-fallback.json", "reason") { line(format!("  Compatible graphics chosen by RWSM: {why}")); }
    if let Ok(losses) = fs::read_to_string(paths::config(root, "gpu-lost")) { line(format!("  GPU losses: {}", losses.trim())); }
    line(format!("  Apps in RWSM: {}", paths::saved(root, "apps.json").as_array().map_or(0, Vec::len)));
    r
}

/// The last bytes of a file, whose end is read once: a busy log may grow meanwhile.
fn tail(file: &Path, bytes: u64) -> String {
    let read = || {
        let mut f = fs::File::open(file)?;
        let end = f.metadata()?.len();
        let count = end.min(bytes);
        f.seek(SeekFrom::Start(end - count))?;
        let mut text = Vec::new();
        f.take(count).read_to_end(&mut text)?;
        std::io::Result::Ok(String::from_utf8_lossy(&text).into_owned())
    };
    read().unwrap_or("(missing)\n".into())
}

fn redact(text: String, secrets: &[String]) -> String {
    secrets.iter().filter(|s| s.len() >= 2).fold(text, |text, secret| text.replace(secret.as_str(), "<redacted>"))
}

/// Writes it in the first of these folders that takes it.
fn write_first(folders: &[PathBuf], name: &str, text: &str) -> Option<PathBuf> { folders.iter().map(|f| f.join(name)).find(|file| fs::write(file, text).is_ok()) }

/// Saves a report with the logs, without the user's name, on the Desktop when that works. Gives back where.
pub fn export(root: &Path) -> Option<PathBuf> {
    let (vm, logs) = (reims::vm_dir(root, runtime::VM), root.join("logs"));
    let (vm_logs, config) = (vm.join("logs"), root.join("runtime\\config"));
    let qemu = fs::metadata(reims::qemu_tool(root, "qemu-system-x86_64.exe")).map_or("(missing)".into(), |m| format!("{} bytes", m.len()));
    let mouse = unsafe { (if GetSystemMetrics(SM_SWAPBUTTON) != 0 { "right (swapped)" } else { "left" }, GetSystemMetrics(SM_CMOUSEBUTTONS)) };
    let mut r = format!("RWSM diagnostic report\n\nMouse: primary button {}, {} buttons\nQEMU: {qemu}\n\n== system ==\n{}", mouse.0, mouse.1, summary(root));
    let mut part = |title: &str, file: &Path, kb: u64| { let _ = write!(r, "\n== {title} ==\n{}", tail(file, kb * 1024)); };
    part("RWSM log (logs\\rwsm.log, tail)", &logs.join("rwsm.log"), 64);
    part("vm.toml", &vm.join("vm.toml"), 8);
    part("runtime log (tail)", &vm_logs.join("qemu.log"), 64);
    part("previous runtime log (tail)", &logs.join("qemu-previous.log"), 24);
    part("setup log (tail)", &logs.join("provision.log"), 64);
    part("daemon runtime log (logs\\runtime.log, tail)", &logs.join("runtime.log"), 48);
    part("window log (logs\\window-stream.log, tail)", &logs.join("window-stream.log"), 16);
    part("serial (tail)", &vm_logs.join("serial.log"), 16);
    part("previous serial (tail)", &logs.join("serial-previous.log"), 8);
    if ["macos27.json", "macos27-build.json"].iter().any(|f| config.join(f).exists()) {
        for name in ["macos27.json", "macos27-build.json", "macos27-apps.json"] { part(name, &config.join(name), 4); }
        for step in fs::read_dir(logs.join("macos27")).into_iter().flatten().flatten() {
            part(&format!("macOS 27 step log {} (tail)", step.file_name().display()), &step.path(), 12);
        }
        part("macOS 27 tune log (tail)", &logs.join("macos27-tune.log"), 8);
    }
    part("apps.json", &config.join("apps.json"), 32);

    let secrets: Vec<String> = ["USERPROFILE", "USERNAME"].iter().filter_map(|v| std::env::var(v).ok()).collect();
    let _ = fs::create_dir_all(&logs);
    let folders: Vec<PathBuf> = shell::known_folder(&FOLDERID_Desktop).into_iter().chain([logs.clone(), std::env::temp_dir()]).collect();
    let name = format!("RWSM-diagnostics-{}-{:03}", log::timestamp().replace([':', '-'], "").replace(' ', "-"), win::ticks() % 1000);
    let mut text = redact(r, &secrets);
    let screens: Vec<(&str, Vec<u8>)> = ["installer-error-screen", "last-installer-screen", "last-account-screen", "last-signin-screen"].into_iter()
        .filter_map(|s| Some((s, qmp::ppm_to_bmp(&fs::read(logs.join(format!("{s}.ppm"))).ok()?)?))).collect();
    for (screen, _) in &screens { let _ = write!(text, "\nSaved setup failure image: {name}.{screen}.bmp\n"); }
    let report = write_first(&folders, &format!("{name}.txt"), &text)?;
    for (screen, picture) in screens { let _ = fs::write(report.with_file_name(format!("{name}.{screen}.bmp")), picture); }
    Some(report)
}

static CRASH_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// A line in logs\rwsm.log when a part of this program fails, and a small dump in logs when all of it does.
pub fn log_crashes(root: &Path) {
    let _ = CRASH_ROOT.set(root.into());
    let show = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(root) = CRASH_ROOT.get() { log::event(root, log::Level::Error, "rwsm", &format!("a part of rwsmd stopped: {info}")); }
        show(info);
    }));
    unsafe { SetUnhandledExceptionFilter(Some(on_crash)); }
}

unsafe extern "system" fn on_crash(info: *const EXCEPTION_POINTERS) -> i32 {
    static ONCE: AtomicBool = AtomicBool::new(false);
    const GO_ON: i32 = 0;   // to Windows' own error handling
    let Some(root) = CRASH_ROOT.get().filter(|_| !ONCE.swap(true, Relaxed)) else { return GO_ON };
    unsafe {
        let (code, at) = (*info).ExceptionRecord.as_ref().map_or((0, std::ptr::null_mut()), |e| (e.ExceptionCode, e.ExceptionAddress));
        let (mut module, mut name) = (std::ptr::null_mut(), [0; 261]);
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, at.cast(), &mut module);
        GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32);
        let file = win::from_wide(&name);
        let dump = format!("rwsmd-crash-{}.dmp", &log::timestamp()[..10]);
        if let Ok(out) = fs::File::create(root.join("logs").join(&dump)) {
            let exception = MINIDUMP_EXCEPTION_INFORMATION { ThreadId: GetCurrentThreadId(), ExceptionPointers: info.cast_mut(), ClientPointers: 0 };
            MiniDumpWriteDump(GetCurrentProcess(), GetCurrentProcessId(), out.as_raw_handle(), MiniDumpNormal, &exception, std::ptr::null(), std::ptr::null());
        }
        log::event(root, log::Level::Error, "rwsm", &format!("rwsmd crashed: exception 0x{code:08X} in {}+0x{:X} (dump: logs\\{dump})",
            file.rsplit('\\').next().unwrap_or("?"), at as usize - module as usize));
    }
    GO_ON
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_has_the_logs_and_no_names() {
        let root = std::env::temp_dir().join(format!("rwsm-report-{}", std::process::id()));
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("log"), "first\nlast\n").unwrap();
        assert_eq!((tail(&root.join("log"), 5), tail(&root.join("log"), 99), tail(&root.join("none"), 5)), ("last\n".into(), "first\nlast\n".into(), "(missing)\n".into()));
        assert_eq!(redact("C:\\Users\\Jo Li\\x Jo Li".into(), &["C:\\Users\\Jo Li".into(), "Jo Li".into(), "x".into()]), "<redacted>\\x <redacted>");
        let file = write_first(&[root.join("not\\there"), root.clone()], "r.txt", "text").unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "text");
        let text = summary(&root);
        assert!(text.starts_with(&format!("RWSM {VERSION}\n")) && text.contains("Runtime: not created") && text.contains("GPU: "), "{text}");
        fs::remove_dir_all(root).unwrap();
    }
}
