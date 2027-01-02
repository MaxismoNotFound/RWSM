//! The PC's GPU: the Vulkan device, its memory, and buffers and images that clean up after themselves.
use crate::formats::{Class, Format, A8};
use crate::state::Texture;
use crate::{fail, Result};
use ash::vk;
use std::any::Any;
use std::ptr::null_mut as null;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub const GENERAL: vk::ImageLayout = vk::ImageLayout::GENERAL;
/// Memory is taken from Vulkan in pieces of this size, and what needs more than a quarter of one gets its own.
const PIECE: u64 = 32 << 20;

/// Pages of the Mac's memory, side by side in this process. They stay there as long as `keep` lives. `writable`: the Mac lets the GPU write to them.
pub struct Window { pub at: *mut u8, pub len: u64, pub writable: bool, pub keep: Box<dyn Any + Send + Sync> }
unsafe impl Send for Window {}
unsafe impl Sync for Window {}

struct Piece { memory: vk::DeviceMemory, kind: u32, images: bool, size: u64, mapped: *mut u8, free: Vec<(u64, u64)> }
unsafe impl Send for Piece {}
/// A part of the GPU's memory.
#[derive(Debug)]
pub struct Room { memory: vk::DeviceMemory, at: u64, size: u64, pub mapped: *mut u8 }
unsafe impl Send for Room {}
unsafe impl Sync for Room {}

pub struct Vulkan {
    pub name: String, /** A graphics card, not the processor's own GPU. */ pub card: bool, _entry: ash::Entry, instance: ash::Instance, physical: vk::PhysicalDevice, pub dev: ash::Device, pub queue: vk::Queue, pub family: u32, memory: vk::PhysicalDeviceMemoryProperties, host: ash::ext::external_memory_host::Device,
    /// Counts the finished work.
    pub done: vk::Semaphore, pub cache: vk::PipelineCache, pub limits: vk::PhysicalDeviceLimits, pub threads_together: u32, /// Most bytes of a buffer.
    most: u64,
    /// What not every GPU can: an empty descriptor, only alpha as a format, numbers that change every few instances.
    pub empty: bool, a8: bool, pub divisor: bool,
    pieces: Mutex<Vec<Piece>>, features: Mutex<HashMap<vk::Format, vk::FormatFeatureFlags>>, pub lost: AtomicBool, fault: Option<ash::ext::device_fault::Device>,
    #[cfg_attr(not(debug_assertions), allow(dead_code))] messenger: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
}

/// What Vulkan's validation layer has to say, for the tests: they turn it on with `RWSM_VULKAN_CHECK`.
pub static MISTAKES: Mutex<Vec<String>> = Mutex::new(Vec::new());
unsafe extern "system" fn say(_: vk::DebugUtilsMessageSeverityFlagsEXT, _: vk::DebugUtilsMessageTypeFlagsEXT, m: *const vk::DebugUtilsMessengerCallbackDataEXT, _: *mut std::ffi::c_void) -> u32 {
    let text = std::ffi::CStr::from_ptr((*m).p_message).to_string_lossy().into_owned();
    if std::env::var_os("RWSM_VULKAN_CHECK").is_some_and(|v| v == "log") { eprintln!("Vulkan: {text}"); }
    MISTAKES.lock().unwrap().push(text);
    0
}

impl Vulkan {
    /// All GPUs that can do what is needed, the fastest kind first. The texts say why others can't.
    pub fn all() -> (Vec<Arc<Vulkan>>, Vec<String>) { unsafe {
        let mut why = Vec::new();
        let entry = match ash::Entry::load() { Ok(e) => e, Err(e) => return (vec![], vec![format!("no Vulkan on this PC: {e}")]) };
        if entry.try_enumerate_instance_version().ok().flatten().unwrap_or(0) < vk::API_VERSION_1_3 { return (vec![], vec!["Vulkan on this PC is older than 1.3".into()]); }
        let checked = std::env::var_os("RWSM_VULKAN_CHECK").is_some() && entry.enumerate_instance_layer_properties().unwrap_or_default().iter().any(|l| l.layer_name_as_c_str() == Ok(c"VK_LAYER_KHRONOS_validation"));
        let (layers, extensions) = if checked { (vec![c"VK_LAYER_KHRONOS_validation".as_ptr()], vec![ash::ext::debug_utils::NAME.as_ptr()]) } else { (vec![], vec![]) };
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let create = vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&extensions);
        let list = match entry.create_instance(&create, None) { Ok(i) => { let all = i.enumerate_physical_devices().unwrap_or_default(); i.destroy_instance(None); all.len() } Err(e) => return (vec![], vec![format!("no Vulkan on this PC: {e}")]) };
        if list == 0 { return (vec![], vec!["no Vulkan on this PC: no GPU has a driver for it".into()]); }
        let mut found = Vec::new();
        for n in 0..list {
            // One instance for each GPU, so that each can be let go alone.
            let Ok(instance) = entry.create_instance(&create, None) else { continue };
            let Some(&physical) = instance.enumerate_physical_devices().unwrap_or_default().get(n) else { instance.destroy_instance(None); continue };
            let kind = instance.get_physical_device_properties(physical).device_type;
            let messenger = checked.then(|| {
                let d = ash::ext::debug_utils::Instance::new(&entry, &instance);
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default().message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR).message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION).pfn_user_callback(Some(say));
                let m = d.create_debug_utils_messenger(&info, None).unwrap_or_default();
                (d, m)
            });
            match Vulkan::open(&entry, instance.clone(), physical, messenger) { Ok(v) => found.push((kind, Arc::new(v))), Err(e) => { why.push(e); instance.destroy_instance(None); } }
        }
        let order = |k: vk::PhysicalDeviceType| match k { vk::PhysicalDeviceType::DISCRETE_GPU => 0, vk::PhysicalDeviceType::INTEGRATED_GPU => 1, _ => 2 };
        found.sort_by_key(|f| order(f.0));
        (found.into_iter().map(|f| f.1).collect(), why)
    } }

    unsafe fn open(entry: &ash::Entry, instance: ash::Instance, physical: vk::PhysicalDevice, messenger: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>) -> Result<Vulkan> {
        let (mut host, mut v11, mut v13) = (vk::PhysicalDeviceExternalMemoryHostPropertiesEXT::default(), vk::PhysicalDeviceVulkan11Properties::default(), vk::PhysicalDeviceVulkan13Properties::default());
        let mut about = vk::PhysicalDeviceProperties2::default().push_next(&mut host).push_next(&mut v11).push_next(&mut v13);
        instance.get_physical_device_properties2(physical, &mut about);
        let (limits, version) = (about.properties.limits, about.properties.api_version);
        let card = about.properties.device_type == vk::PhysicalDeviceType::DISCRETE_GPU;
        let name = about.properties.device_name_as_c_str().unwrap_or(c"a GPU").to_string_lossy().into_owned();
        let threads_together = v11.subgroup_size;
        if version < vk::API_VERSION_1_3 { return Err(format!("{name} has only Vulkan {}.{}, 1.3 is needed: update its driver", vk::api_version_major(version), vk::api_version_minor(version))); }
        let has = instance.enumerate_device_extension_properties(physical).unwrap_or_default();
        let has = |n: &std::ffi::CStr| has.iter().any(|e| e.extension_name_as_c_str() == Ok(n));
        if !has(ash::ext::external_memory_host::NAME) || host.min_imported_host_pointer_alignment > 4096 { return Err(format!("{name} can't use macOS's memory: update its driver")); }

        let mut extensions = vec![ash::ext::external_memory_host::NAME.as_ptr()];
        let (mut f11, mut f12, mut f13) = (vk::PhysicalDeviceVulkan11Features::default(), vk::PhysicalDeviceVulkan12Features::default(), vk::PhysicalDeviceVulkan13Features::default());
        let mut faults = vk::PhysicalDeviceFaultFeaturesEXT::default();
        let (mut robust, mut five, mut divide) = (vk::PhysicalDeviceRobustness2FeaturesEXT::default(), vk::PhysicalDeviceMaintenance5FeaturesKHR::default(), vk::PhysicalDeviceVertexAttributeDivisorFeaturesKHR::default());
        let mut f = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13);
        if has(ash::ext::robustness2::NAME) { extensions.push(ash::ext::robustness2::NAME.as_ptr()); f = f.push_next(&mut robust); }
        if has(ash::khr::maintenance5::NAME) { extensions.push(ash::khr::maintenance5::NAME.as_ptr()); f = f.push_next(&mut five); }
        if has(ash::khr::vertex_attribute_divisor::NAME) { extensions.push(ash::khr::vertex_attribute_divisor::NAME.as_ptr()); f = f.push_next(&mut divide); }
        if has(ash::ext::device_fault::NAME) { extensions.push(ash::ext::device_fault::NAME.as_ptr()); f = f.push_next(&mut faults); }
        instance.get_physical_device_features2(physical, &mut f);
        // Everything that the GPU has, except checks that cost speed and what only tools need. The checks of buffers stay: corners and indices outside of one read as zeros, and without the second kind a program with wrong indices ends the GPU's driver.
        let core = f.features;
        (robust.robust_image_access2, f13.robust_image_access) = (0, 0);
        (f12.buffer_device_address_capture_replay, f12.buffer_device_address_multi_device) = (0, 0);
        let need = [("addresses of buffers", f12.buffer_device_address), ("16-bit floats", f12.shader_float16), ("8-bit numbers", f12.shader_int8), ("16-bit numbers", core.shader_int16), ("64-bit numbers", core.shader_int64), ("counting semaphores", f12.timeline_semaphore), ("query resets", f12.host_query_reset),
            ("lists with gaps", f12.descriptor_binding_partially_bound), ("passes without objects", f13.dynamic_rendering), ("the newer barriers", f13.synchronization2), ("blending for each target", core.independent_blend), ("writing without a format", core.shader_storage_image_write_without_format)];
        if let Some(n) = need.iter().find(|n| n.1 == 0) { return Err(format!("{name} can't do enough: {} missing", n.0)); }
        // Family 0 draws, computes and copies on every GPU that has a screen.
        let families = instance.get_physical_device_queue_family_properties(physical);
        let Some(family) = families.iter().position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)) else { return Err(format!("{name} can't draw")) };
        let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family as u32).queue_priorities(&[1.0])];
        let (empty, a8, divisor) = (robust.null_descriptor != 0, five.maintenance5 != 0, divide.vertex_attribute_instance_rate_divisor != 0);
        // They still point at each other from the question above.
        (f11.p_next, f12.p_next, f13.p_next, robust.p_next, five.p_next, divide.p_next, faults.p_next, faults.device_fault_vendor_binary) = (null(), null(), null(), null(), null(), null(), null(), 0);
        let mut f = vk::PhysicalDeviceFeatures2::default().features(core).push_next(&mut f11).push_next(&mut f12).push_next(&mut f13);
        if has(ash::ext::robustness2::NAME) { f = f.push_next(&mut robust); }
        if has(ash::khr::maintenance5::NAME) { f = f.push_next(&mut five); }
        if has(ash::khr::vertex_attribute_divisor::NAME) { f = f.push_next(&mut divide); }
        if has(ash::ext::device_fault::NAME) { f = f.push_next(&mut faults); }
        let dev = instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&extensions).push_next(&mut f), None).map_err(|e| format!("{name} doesn't start: {e}"))?;
        let mut counts = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let done = dev.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut counts), None).map_err(|e| format!("{name}: {e}"))?;
        let cache = dev.create_pipeline_cache(&Default::default(), None).unwrap_or_default();
        Ok(Vulkan { name, card, _entry: entry.clone(), physical, queue: dev.get_device_queue(family as u32, 0), family: family as u32, memory: instance.get_physical_device_memory_properties(physical), host: ash::ext::external_memory_host::Device::new(&instance, &dev), done, cache, limits, threads_together, most: v13.max_buffer_size, empty, a8, divisor, pieces: Default::default(), features: Default::default(), lost: AtomicBool::new(false), fault: (faults.device_fault != 0).then(|| ash::ext::device_fault::Device::new(&instance, &dev)), messenger, instance, dev })
    }

    /// An error as text. A GPU that is gone is remembered.
    pub fn wrong(&self, what: &str, e: vk::Result) -> String { if e == vk::Result::ERROR_DEVICE_LOST { self.lost.store(true, Relaxed); } format!("{what}: {e}") }

    /// Why the GPU was lost, as far as its driver tells: a text, and the addresses that something wrong was done with.
    pub fn fault(&self) -> (String, Vec<u64>) { unsafe {
        let Some(get) = self.fault.as_ref().map(|f| f.fp().get_device_fault_info_ext) else { return Default::default() };
        let mut counts = vk::DeviceFaultCountsEXT::default();
        if get(self.dev.handle(), &mut counts, std::ptr::null_mut()).result().is_err() { return Default::default(); }
        let (mut places, mut more) = (vec![vk::DeviceFaultAddressInfoEXT::default(); counts.address_info_count as usize], vec![vk::DeviceFaultVendorInfoEXT::default(); counts.vendor_info_count as usize]);
        counts.vendor_binary_size = 0;
        let mut info = vk::DeviceFaultInfoEXT { p_address_infos: places.as_mut_ptr(), p_vendor_infos: more.as_mut_ptr(), ..Default::default() };
        if get(self.dev.handle(), &mut counts, &mut info).as_raw() < 0 { return Default::default(); }
        let texts = std::iter::once(info.description_as_c_str()).chain(more.iter().map(|m| m.description_as_c_str())).filter_map(|t| t.ok()).map(|t| t.to_string_lossy().into_owned()).filter(|t| !t.is_empty());
        (texts.collect::<Vec<_>>().join("; "), places.iter().map(|p| p.reported_address).collect())
    } }

    /// What a format can do in an image.
    pub fn can(&self, f: vk::Format) -> vk::FormatFeatureFlags { *self.features.lock().unwrap().entry(f).or_insert_with(|| unsafe { self.instance.get_physical_device_format_properties(self.physical, f) }.optimal_tiling_features) }

    /// Metal's format on this GPU. The flag: only the first number is there, and it is alpha.
    pub fn format(&self, metal: u16) -> Result<(Format, bool)> {
        let Some(mut f) = crate::formats::format(metal) else { return Err(format!("textures of Metal's format {metal}")) };
        let alone = metal == A8 && !self.a8;
        if alone { f.vk = vk::Format::R8_UNORM; }
        // Some GPUs have stencils only together with depth. The depth is never used then.
        if f.vk == vk::Format::S8_UINT && self.can(f.vk).is_empty() { f.vk = [vk::Format::D24_UNORM_S8_UINT, vk::Format::D32_SFLOAT_S8_UINT].into_iter().find(|&f| !self.can(f).is_empty()).unwrap_or(f.vk); }
        if self.can(f.vk).is_empty() { return Err(format!("this GPU has no textures of format {:?}", f.vk)); }
        Ok((f, alone))
    }

    fn room(&self, need: vk::MemoryRequirements, wants: &[vk::MemoryPropertyFlags], images: bool) -> Result<Room> { unsafe {
        let Some(kind) = wants.iter().find_map(|&want| (0..self.memory.memory_type_count).find(|&n| need.memory_type_bits >> n & 1 == 1 && self.memory.memory_types[n as usize].property_flags.contains(want))) else { return Err("this GPU has no memory of the right kind".into()) };
        let mut pieces = self.pieces.lock().unwrap();
        for p in pieces.iter_mut().filter(|p| p.kind == kind && p.images == images) {
            let Some((n, at)) = p.free.iter().enumerate().find_map(|(n, &(start, len))| { let at = start.next_multiple_of(need.alignment); (at + need.size <= start + len).then_some((n, at)) }) else { continue };
            let (start, len) = p.free.remove(n);
            for part in [(at + need.size, start + len - at - need.size), (start, at - start)] { if part.1 > 0 { p.free.insert(n, part); } }
            return Ok(Room { memory: p.memory, at, size: need.size, mapped: if p.mapped.is_null() { p.mapped } else { p.mapped.add(at as usize) } });
        }
        let size = if need.size > PIECE / 4 { need.size } else { PIECE };
        let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let memory = self.dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(kind).push_next(&mut flags), None).map_err(|e| self.wrong(&format!("{} MB of the GPU's memory", size >> 20), e))?;
        let mapped = if self.memory.memory_types[kind as usize].property_flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) && !images { self.dev.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()).unwrap_or(std::ptr::null_mut()).cast() } else { std::ptr::null_mut() };
        pieces.push(Piece { memory, kind, images, size, mapped, free: if size > need.size { vec![(need.size, size - need.size)] } else { vec![] } });
        Ok(Room { memory, at: 0, size: need.size, mapped })
    } }

    fn give(&self, r: &Room) {
        let mut pieces = self.pieces.lock().unwrap();
        let Some(n) = pieces.iter().position(|p| p.memory == r.memory) else { return };
        let p = &mut pieces[n];
        let i = p.free.partition_point(|f| f.0 < r.at);
        p.free.insert(i, (r.at, r.size));
        for i in [i + 1, i] { if i > 0 && i < p.free.len() && p.free[i - 1].0 + p.free[i - 1].1 == p.free[i].0 { p.free[i - 1].1 += p.free[i].1; p.free.remove(i); } }
        let (kind, images, size) = (p.kind, p.images, p.size);
        let whole = |p: &Piece| p.free.first() == Some(&(0, p.size));
        // One empty piece stays, for what comes next.
        if whole(p) && (size != PIECE || pieces.iter().filter(|p| p.kind == kind && p.images == images && p.size == PIECE && whole(p)).count() > 1) { let p = pieces.swap_remove(n); unsafe { self.dev.free_memory(p.memory, None); } }
    }
}

impl Drop for Vulkan {
    fn drop(&mut self) { unsafe {
        let _ = self.dev.device_wait_idle();
        self.dev.destroy_semaphore(self.done, None);
        self.dev.destroy_pipeline_cache(self.cache, None);
        for p in self.pieces.get_mut().unwrap().drain(..) { self.dev.free_memory(p.memory, None); }
        self.dev.destroy_device(None);
        if let Some((d, m)) = &self.messenger { d.destroy_debug_utils_messenger(*m, None); }
        self.instance.destroy_instance(None);
    } }
}

enum Home { Own(Room), Mac(vk::DeviceMemory, #[allow(dead_code)] Window) }
/// A buffer in the GPU's memory or right in the Mac's.
pub struct Buffer { vulkan: Arc<Vulkan>, pub raw: vk::Buffer, pub address: u64, pub len: u64, home: Home }
#[derive(Clone, Copy, PartialEq)]
pub enum Where { Gpu, /// The PC writes, the GPU reads.
    Both, /// In the PC's memory, for both to read and write.
    Pc }

const USES: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw() | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw() | vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw() | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER.as_raw() | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER.as_raw()
    | vk::BufferUsageFlags::VERTEX_BUFFER.as_raw() | vk::BufferUsageFlags::INDEX_BUFFER.as_raw() | vk::BufferUsageFlags::INDIRECT_BUFFER.as_raw() | vk::BufferUsageFlags::TRANSFER_SRC.as_raw() | vk::BufferUsageFlags::TRANSFER_DST.as_raw());

impl Buffer {
    pub fn new(v: &Arc<Vulkan>, len: u64, place: Where) -> Result<Buffer> { unsafe {
        if len > v.most { fail!("a buffer of {len:#x} bytes") }
        let raw = v.dev.create_buffer(&vk::BufferCreateInfo::default().size(len).usage(USES), None).map_err(|e| v.wrong("a buffer", e))?;
        let need = v.dev.get_buffer_memory_requirements(raw);
        use vk::MemoryPropertyFlags as P;
        let both = P::HOST_VISIBLE | P::HOST_COHERENT;
        let wants = match place { Where::Gpu => vec![P::DEVICE_LOCAL], Where::Both => vec![P::DEVICE_LOCAL | both, both], Where::Pc => vec![both | P::HOST_CACHED, both] };
        let room = v.room(need, &wants, false).inspect_err(|_| v.dev.destroy_buffer(raw, None))?;
        let _ = v.dev.bind_buffer_memory(raw, room.memory, room.at);
        Ok(Buffer { vulkan: v.clone(), raw, address: v.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(raw)), len, home: Home::Own(room) })
    } }

    /// The Mac's own memory, without a copy: both sides see at once what the other one writes.
    pub fn on(v: &Arc<Vulkan>, window: Window) -> Result<Buffer> { unsafe {
        let kind = vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT;
        let mut can = vk::MemoryHostPointerPropertiesEXT::default();
        (v.host.fp().get_memory_host_pointer_properties_ext)(v.dev.handle(), kind, window.at.cast(), &mut can).result().map_err(|e| v.wrong("the Mac's memory", e))?;
        let mut outside = vk::ExternalMemoryBufferCreateInfo::default().handle_types(kind);
        let raw = v.dev.create_buffer(&vk::BufferCreateInfo::default().size(window.len).usage(USES).push_next(&mut outside), None).map_err(|e| v.wrong("a buffer", e))?;
        let need = v.dev.get_buffer_memory_requirements(raw);
        let (mut from, mut flags) = (vk::ImportMemoryHostPointerInfoEXT::default().handle_type(kind).host_pointer(window.at.cast()), vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS));
        let info = vk::MemoryAllocateInfo::default().allocation_size(window.len).memory_type_index((need.memory_type_bits & can.memory_type_bits).trailing_zeros().min(31)).push_next(&mut from).push_next(&mut flags);
        let memory = v.dev.allocate_memory(&info, None).map_err(|e| { v.dev.destroy_buffer(raw, None); v.wrong(&format!("{} KB of the Mac's memory", window.len >> 10), e) })?;
        let _ = v.dev.bind_buffer_memory(raw, memory, 0);
        Ok(Buffer { vulkan: v.clone(), raw, address: v.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(raw)), len: window.len, home: Home::Mac(memory, window) })
    } }

    /// Writes from the PC. Only for `Where::Both`, and what fits.
    pub fn write(&self, at: u64, bytes: &[u8]) {
        if let Home::Own(r) = &self.home { if !r.mapped.is_null() && at + bytes.len() as u64 <= self.len { unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), r.mapped.add(at as usize), bytes.len()); } } }
    }
    fn mapped(&self) -> (*mut u8, usize) { match &self.home { Home::Own(r) if !r.mapped.is_null() => (r.mapped, self.len as usize), _ => (std::ptr::dangling_mut(), 0) } }
    /// Its content, empty without one that the PC sees. The GPU has to be done with it.
    pub fn bytes(&self) -> &[u8] { let (at, len) = self.mapped(); unsafe { std::slice::from_raw_parts(at, len) } }
    pub fn bytes_mut(&mut self) -> &mut [u8] { let (at, len) = self.mapped(); unsafe { std::slice::from_raw_parts_mut(at, len) } }
    pub fn holds(&self, at: u64, len: u64) -> bool { at.checked_add(len).is_some_and(|end| end <= self.len) }
}
impl Drop for Buffer {
    fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_buffer(self.raw, None); match &self.home { Home::Own(r) => self.vulkan.give(r), Home::Mac(m, _) => self.vulkan.dev.free_memory(*m, None) } } }
}

/// What part of an image is seen, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Look { pub kind: vk::ImageViewType, pub format: u16, pub aspect: vk::ImageAspectFlags, pub levels: (u32, u32), pub slices: (u32, u32), pub usage: vk::ImageUsageFlags }

pub struct Image { vulkan: Arc<Vulkan>, pub raw: vk::Image, pub format: Format, pub about: Texture, room: Room, looks: Mutex<HashMap<Look, vk::ImageView>> }

impl Image {
    /// `shared`: a shared picture, which each program can see in another way.
    pub fn new(v: &Arc<Vulkan>, t: &Texture, shared: bool) -> Result<Image> { unsafe {
        use vk::{FormatFeatureFlags as Can, ImageCreateFlags as Flags, ImageUsageFlags as Use};
        let (format, _) = v.format(t.format)?;
        let can = v.can(format.vk);
        let any = t.usage == 0 || shared;
        let mut usage = Use::TRANSFER_SRC | Use::TRANSFER_DST;
        if can.contains(Can::SAMPLED_IMAGE) { usage |= Use::SAMPLED; }
        if can.contains(Can::COLOR_ATTACHMENT) { usage |= Use::COLOR_ATTACHMENT; }
        if can.contains(Can::DEPTH_STENCIL_ATTACHMENT) { usage |= Use::DEPTH_STENCIL_ATTACHMENT; }
        let twin = [10, 11, 30, 31, 70, 71, 80, 81].contains(&t.format) || format.compressed();
        let mut flags = Flags::empty();
        if (any || twin || t.usage & 16 != 0) && format.class != Class::Depth { flags |= Flags::MUTABLE_FORMAT; }
        if (t.usage & 2 != 0 || any) && t.samples == 1 && format.class != Class::Depth && !format.compressed() { if can.contains(Can::STORAGE_IMAGE) { usage |= Use::STORAGE; } else if flags.contains(Flags::MUTABLE_FORMAT) && t.usage & 2 != 0 { usage |= Use::STORAGE; flags |= Flags::EXTENDED_USAGE; } }
        let of = match t.kind { 0 | 1 => vk::ImageType::TYPE_1D, 7 => vk::ImageType::TYPE_3D, _ => vk::ImageType::TYPE_2D };
        if of == vk::ImageType::TYPE_2D && t.samples == 1 && t.layers % 6 == 0 && t.size[0] == t.size[1] { flags |= Flags::CUBE_COMPATIBLE; }
        if of == vk::ImageType::TYPE_3D && usage.contains(Use::COLOR_ATTACHMENT) { flags |= Flags::TYPE_2D_ARRAY_COMPATIBLE; }
        // More levels than halving gives, or a size that this GPU doesn't have, is for Vulkan to never see.
        let size = vk::Extent3D { width: t.size[0], height: t.size[1], depth: t.size[2] };
        let most = v.instance.get_physical_device_image_format_properties(v.physical, format.vk, of, vk::ImageTiling::OPTIMAL, usage, flags).map_err(|e| v.wrong(&format!("a texture of format {:?} for {usage:?}", format.vk), e))?;
        let fits = size.width <= most.max_extent.width && size.height <= most.max_extent.height && size.depth <= most.max_extent.depth && t.layers <= most.max_array_layers && t.levels <= most.max_mip_levels.min(32 - t.size.iter().max().unwrap().leading_zeros()) && most.sample_counts.contains(vk::SampleCountFlags::from_raw(t.samples))
            && (of == vk::ImageType::TYPE_3D || size.depth == 1) && (of != vk::ImageType::TYPE_1D || size.height == 1) && (of != vk::ImageType::TYPE_3D || t.layers == 1) && (t.samples == 1 || t.levels == 1);
        if !fits { return Err(format!("this GPU has no texture like {t:?}")); }
        let raw = v.dev.create_image(&vk::ImageCreateInfo::default().flags(flags).image_type(of).format(format.vk).extent(size).mip_levels(t.levels).array_layers(t.layers).samples(vk::SampleCountFlags::from_raw(t.samples)).usage(usage), None).map_err(|e| v.wrong("a texture", e))?;
        let room = v.room(v.dev.get_image_memory_requirements(raw), &[vk::MemoryPropertyFlags::DEVICE_LOCAL], true).inspect_err(|_| v.dev.destroy_image(raw, None))?;
        let _ = v.dev.bind_image_memory(raw, room.memory, room.at);
        Ok(Image { vulkan: v.clone(), raw, format, about: *t, room, looks: Default::default() })
    } }

    pub fn whole(&self) -> vk::ImageSubresourceRange { vk::ImageSubresourceRange { aspect_mask: self.format.aspect(), base_mip_level: 0, level_count: self.about.levels, base_array_layer: 0, layer_count: self.about.layers } }
    pub fn size(&self, level: u32) -> [u32; 3] { self.about.size.map(|s| (s >> level).max(1)) }

    pub fn look(&self, l: Look) -> Result<vk::ImageView> {
        let mut looks = self.looks.lock().unwrap();
        if let Some(&v) = looks.get(&l) { return Ok(v); }
        let slices = if self.about.kind == 7 && l.kind != vk::ImageViewType::TYPE_3D { self.size(l.levels.0)[2] } else { self.about.layers };
        if l.levels.1 == 0 || l.slices.1 == 0 || l.levels.0.saturating_add(l.levels.1) > self.about.levels || l.slices.0.saturating_add(l.slices.1) > slices { return Err(format!("a view of what isn't there: {l:?} of {:?}", self.about)); }
        let (format, alone) = self.vulkan.format(l.format)?;
        // Depth and stencil are looked at in the image's own format.
        let vk_format = if self.format.class == Class::Depth { self.format.vk } else { format.vk };
        if format.class != Class::Depth && (format.bytes, format.block) != (self.format.bytes, self.format.block) || (format.class == Class::Depth) != (self.format.class == Class::Depth) { return Err(format!("a texture of format {} seen as {}", self.about.format, l.format)); }
        let aspect = if l.aspect.is_empty() { match l.format { 253 | 261 | 262 => vk::ImageAspectFlags::STENCIL, _ if self.format.class == Class::Depth => vk::ImageAspectFlags::DEPTH, _ => vk::ImageAspectFlags::COLOR } } else { l.aspect };
        use vk::ComponentSwizzle as S;
        let parts = if alone && !l.usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) { vk::ComponentMapping { r: S::ZERO, g: S::ZERO, b: S::ZERO, a: S::R } } else { Default::default() };
        let mut usage = vk::ImageViewUsageCreateInfo::default().usage(l.usage);
        let range = vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: l.levels.0, level_count: l.levels.1, base_array_layer: l.slices.0, layer_count: l.slices.1 };
        let v = unsafe { self.vulkan.dev.create_image_view(&vk::ImageViewCreateInfo::default().image(self.raw).view_type(l.kind).format(vk_format).components(parts).subresource_range(range).push_next(&mut usage), None) }.map_err(|e| self.vulkan.wrong("a view", e))?;
        looks.insert(l, v);
        Ok(v)
    }
}
impl Drop for Image {
    fn drop(&mut self) { unsafe { for v in self.looks.get_mut().unwrap().values() { self.vulkan.dev.destroy_image_view(*v, None); } self.vulkan.dev.destroy_image(self.raw, None); self.vulkan.give(&self.room); } }
}
