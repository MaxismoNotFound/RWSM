//! Just enough Vulkan to run translated shaders once and look at the results. What is missing here on purpose: speed.
use ash::vk::{self, Handle as _};
use rwsm_gpu::{Binding, Shader, Stage, TABLE};
use std::collections::HashMap;
use std::sync::Mutex;

/// What the validation layer has to say. It is used if it is installed or `VK_LAYER_PATH` names its folder.
pub static MISTAKES: Mutex<Vec<String>> = Mutex::new(Vec::new());
unsafe extern "system" fn say(_: vk::DebugUtilsMessageSeverityFlagsEXT, _: vk::DebugUtilsMessageTypeFlagsEXT, m: *const vk::DebugUtilsMessengerCallbackDataEXT, _: *mut std::ffi::c_void) -> u32 {
    MISTAKES.lock().unwrap().push(std::ffi::CStr::from_ptr((*m).p_message).to_string_lossy().into_owned());
    0
}

pub struct Gpu { pub name: String, _entry: ash::Entry, pub dev: ash::Device, queue: vk::Queue, pool: vk::CommandPool, memory: vk::PhysicalDeviceMemoryProperties, pub heap: vk::Buffer, mapped: *mut u8, address: u64, next: u64 }
pub const HEAP: u64 = 32 << 20;

/// What a shader finds at its slots.
#[derive(Default, Clone)]
pub struct Things { pub buffers: Vec<(u32, u64)>, pub textures: HashMap<u32, vk::ImageView>, pub samplers: HashMap<u32, vk::Sampler>, /// The lists for argument buffers.
    pub listed: (Vec<vk::ImageView>, Vec<vk::Sampler>) }
pub struct Drawing<'a> { pub vertex: (&'a Shader, &'a Things), pub fragment: (&'a Shader, &'a Things), pub topology: vk::PrimitiveTopology, pub attributes: &'a [(u32, vk::Format, u32)], pub stride: u32, pub vertices: u64, pub count: u32, pub instances: std::ops::Range<u32>, pub targets: &'a [(vk::Format, vk::ImageView)], pub depth: vk::ImageView, pub size: u32 }

/// Every GPU that can do what RWSM needs.
pub fn all() -> Vec<Gpu> { unsafe {
    let Ok(entry) = ash::Entry::load() else { return vec![] };
    let layer = c"VK_LAYER_KHRONOS_validation";
    let layers: Vec<_> = entry.enumerate_instance_layer_properties().unwrap_or_default().iter().any(|l| l.layer_name_as_c_str() == Ok(layer)).then_some(layer.as_ptr()).into_iter().collect();
    let extensions: Vec<_> = layers.iter().map(|_| ash::ext::debug_utils::NAME.as_ptr()).collect();
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
    let Ok(instance) = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&extensions), None) else { return vec![] };
    if layers.is_empty() { println!("without the validation layer"); } else {
        let info = vk::DebugUtilsMessengerCreateInfoEXT::default().message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR).message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION).pfn_user_callback(Some(say));
        ash::ext::debug_utils::Instance::new(&entry, &instance).create_debug_utils_messenger(&info, None).unwrap();
    }
    let mut found = Vec::new();
    for p in instance.enumerate_physical_devices().unwrap_or_default() {
        let about = instance.get_physical_device_properties(p);
        let name = about.device_name_as_c_str().unwrap().to_string_lossy().into_owned();
        if about.api_version < vk::API_VERSION_1_3 { println!("{name} has no Vulkan 1.3"); continue; }
        let (mut f11, mut f12, mut f13) = (vk::PhysicalDeviceVulkan11Features::default(), vk::PhysicalDeviceVulkan12Features::default(), vk::PhysicalDeviceVulkan13Features::default());
        let mut f = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13);
        instance.get_physical_device_features2(p, &mut f);
        f.features.robust_buffer_access = 0;
        let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&[1.0])];
        let Ok(dev) = instance.create_device(p, &vk::DeviceCreateInfo::default().queue_create_infos(&queues).push_next(&mut f), None) else { println!("{name} doesn't start"); continue };
        if f12.buffer_device_address == 0 || f12.shader_float16 == 0 || f12.shader_int8 == 0 { println!("{name} can't do enough"); continue; }
        let pool = dev.create_command_pool(&vk::CommandPoolCreateInfo::default(), None).unwrap();
        let mut g = Gpu { name, _entry: entry.clone(), queue: dev.get_device_queue(0, 0), pool, memory: instance.get_physical_device_memory_properties(p), heap: vk::Buffer::null(), mapped: std::ptr::null_mut(), address: 0, next: 0, dev };
        g.heap = g.dev.create_buffer(&vk::BufferCreateInfo::default().size(HEAP).usage(vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS | vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::VERTEX_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST), None).unwrap();
        let memory = g.room(g.dev.get_buffer_memory_requirements(g.heap), vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT);
        g.dev.bind_buffer_memory(g.heap, memory, 0).unwrap();
        g.mapped = g.dev.map_memory(memory, 0, HEAP, vk::MemoryMapFlags::empty()).unwrap() as *mut u8;
        g.address = g.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(g.heap));
        found.push(g);
    }
    found
} }

impl Gpu {
    unsafe fn room(&self, need: vk::MemoryRequirements, want: vk::MemoryPropertyFlags) -> vk::DeviceMemory {
        let kind = (0..self.memory.memory_type_count).find(|&n| need.memory_type_bits >> n & 1 == 1 && self.memory.memory_types[n as usize].property_flags.contains(want)).unwrap();
        let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        self.dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(need.size).memory_type_index(kind).push_next(&mut flags), None).unwrap()
    }
    /// Puts bytes where the GPU sees them and returns their address.
    pub fn put(&mut self, bytes: &[u8]) -> u64 {
        let at = self.next.next_multiple_of(256);
        self.next = at + bytes.len() as u64;
        assert!(self.next <= HEAP);
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapped.add(at as usize), bytes.len()); }
        self.address + at
    }
    pub fn put32(&mut self, words: &[u32]) -> u64 { self.put(&words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>()) }
    pub fn get(&self, address: u64, length: usize) -> Vec<u8> { unsafe { std::slice::from_raw_parts(self.mapped.add((address - self.address) as usize), length).to_vec() } }
    pub fn get32(&self, address: u64, count: usize) -> Vec<u32> { self.get(address, count * 4).chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect() }

    fn submit(&self, f: impl FnOnce(vk::CommandBuffer)) { unsafe {
        let c = self.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1)).unwrap()[0];
        self.dev.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default()).unwrap();
        let all = [vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::MEMORY_WRITE).dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)];
        let wait = || self.dev.cmd_pipeline_barrier(c, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &all, &[], &[]);
        wait(); f(c); wait();
        self.dev.end_command_buffer(c).unwrap();
        self.dev.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&[c])], vk::Fence::null()).unwrap();
        self.dev.queue_wait_idle(self.queue).unwrap();
    } }

    /// An image with its content: for each level all layers one after the other.
    pub fn image(&mut self, kind: vk::ImageViewType, format: vk::Format, size: [u32; 3], layers: u32, levels: &[Vec<u8>]) -> (vk::Image, vk::ImageView) { unsafe {
        let depth = format == vk::Format::D32_SFLOAT;
        let aspect = if depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
        let of = match kind { vk::ImageViewType::TYPE_1D => vk::ImageType::TYPE_1D, vk::ImageViewType::TYPE_3D => vk::ImageType::TYPE_3D, _ => vk::ImageType::TYPE_2D };
        let mut usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
        if depth { usage |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT; } else if of != vk::ImageType::TYPE_3D { usage |= vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::COLOR_ATTACHMENT; }
        let flags = if kind == vk::ImageViewType::CUBE { vk::ImageCreateFlags::CUBE_COMPATIBLE } else { vk::ImageCreateFlags::empty() };
        let i = self.dev.create_image(&vk::ImageCreateInfo::default().flags(flags).image_type(of).format(format).extent(vk::Extent3D { width: size[0], height: size[1], depth: size[2] }).mip_levels(levels.len().max(1) as u32).array_layers(layers).samples(vk::SampleCountFlags::TYPE_1).usage(usage), None).unwrap();
        let memory = self.room(self.dev.get_image_memory_requirements(i), vk::MemoryPropertyFlags::DEVICE_LOCAL);
        self.dev.bind_image_memory(i, memory, 0).unwrap();
        let whole = vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: 0, level_count: levels.len().max(1) as u32, base_array_layer: 0, layer_count: layers };
        let copies: Vec<_> = levels.iter().enumerate().map(|(n, bytes)| vk::BufferImageCopy::default().buffer_offset(self.put(bytes) - self.address).image_subresource(vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: n as u32, base_array_layer: 0, layer_count: layers }).image_extent(vk::Extent3D { width: size[0] >> n, height: (size[1] >> n).max(1), depth: (size[2] >> n).max(1) })).collect();
        self.submit(|c| {
            self.dev.cmd_pipeline_barrier(c, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::ALL_COMMANDS, vk::DependencyFlags::empty(), &[], &[], &[vk::ImageMemoryBarrier::default().dst_access_mask(vk::AccessFlags::MEMORY_WRITE).new_layout(vk::ImageLayout::GENERAL).image(i).subresource_range(whole).src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)]);
            if !copies.is_empty() { self.dev.cmd_copy_buffer_to_image(c, self.heap, i, vk::ImageLayout::GENERAL, &copies); }
        });
        (i, self.dev.create_image_view(&vk::ImageViewCreateInfo::default().image(i).view_type(kind).format(format).subresource_range(whole), None).unwrap())
    } }
    /// The first level and layer of an image.
    pub fn read_image(&mut self, i: vk::Image, format: vk::Format, size: u32, bytes: usize) -> Vec<u8> { unsafe {
        let at = self.put(&vec![0; (size * size) as usize * bytes]);
        let aspect_mask = if format == vk::Format::D32_SFLOAT { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
        self.submit(|c| self.dev.cmd_copy_image_to_buffer(c, i, vk::ImageLayout::GENERAL, self.heap, &[vk::BufferImageCopy::default().buffer_offset(at - self.address).image_subresource(vk::ImageSubresourceLayers { aspect_mask, mip_level: 0, base_array_layer: 0, layer_count: 1 }).image_extent(vk::Extent3D { width: size, height: size, depth: 1 })]));
        self.get(at, (size * size) as usize * bytes)
    } }

    /// A sampler from Apple's bits for the ones that are written in a shader.
    pub fn sampler(&self, bits: u64, compare: bool) -> vk::Sampler {
        let at = |n: u32| match bits >> n & 7 { 1 => vk::SamplerAddressMode::CLAMP_TO_EDGE, 2 => vk::SamplerAddressMode::REPEAT, 3 => vk::SamplerAddressMode::MIRRORED_REPEAT, _ => vk::SamplerAddressMode::CLAMP_TO_BORDER };
        let filter = |n: u32| if bits >> n & 1 == 1 { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let how = match bits >> 16 & 15 { 1 => vk::CompareOp::LESS, 2 => vk::CompareOp::LESS_OR_EQUAL, 3 => vk::CompareOp::GREATER, 4 => vk::CompareOp::GREATER_OR_EQUAL, 5 => vk::CompareOp::EQUAL, 6 => vk::CompareOp::NOT_EQUAL, 7 => vk::CompareOp::ALWAYS, _ => vk::CompareOp::NEVER };
        let levels = bits >> 13 & 3;
        let info = vk::SamplerCreateInfo::default().address_mode_u(at(0)).address_mode_v(at(3)).address_mode_w(at(6)).mag_filter(filter(9)).min_filter(filter(11)).mipmap_mode(if levels == 2 { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST })
            .compare_enable(compare).compare_op(how).max_lod(if levels == 0 { 0.0 } else { vk::LOD_CLAMP_NONE });
        unsafe { self.dev.create_sampler(&info, None).unwrap() }
    }

    fn layout(&self, s: &Shader) -> vk::DescriptorSetLayout {
        let stage = match s.stage { Stage::Vertex => vk::ShaderStageFlags::VERTEX, Stage::Fragment => vk::ShaderStageFlags::FRAGMENT, Stage::Compute => vk::ShaderStageFlags::COMPUTE };
        let all: Vec<_> = s.bindings.iter().enumerate().map(|(n, b)| vk::DescriptorSetLayoutBinding::default().binding(n as u32).descriptor_type(kind(b)).descriptor_count(1).stage_flags(stage)).collect();
        unsafe { self.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&all), None).unwrap() }
    }
    /// The lists for argument buffers: 4 of each kind.
    fn lists(&self) -> vk::DescriptorSetLayout {
        let all: Vec<_> = [vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::STORAGE_IMAGE, vk::DescriptorType::SAMPLER].into_iter().enumerate().map(|(n, t)| vk::DescriptorSetLayoutBinding::default().binding(n as u32).descriptor_type(t).descriptor_count(4).stage_flags(vk::ShaderStageFlags::ALL)).collect();
        let flags = [vk::DescriptorBindingFlags::PARTIALLY_BOUND; 3];
        let mut more = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
        unsafe { self.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&all).push_next(&mut more), None).unwrap() }
    }
    fn set(&self, layout: vk::DescriptorSetLayout) -> vk::DescriptorSet { unsafe {
        let sizes = [vk::DescriptorType::UNIFORM_BUFFER, vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::STORAGE_IMAGE, vk::DescriptorType::SAMPLER].map(|ty| vk::DescriptorPoolSize { ty, descriptor_count: 32 });
        let pool = self.dev.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None).unwrap();
        self.dev.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&[layout])).unwrap()[0]
    } }
    fn write(&self, set: vk::DescriptorSet, binding: u32, element: u32, kind: vk::DescriptorType, image: vk::DescriptorImageInfo, buffer: vk::DescriptorBufferInfo) {
        let (images, buffers) = ([image], [buffer]);
        let w = vk::WriteDescriptorSet::default().dst_set(set).dst_binding(binding).dst_array_element(element).descriptor_type(kind).descriptor_count(1);
        let w = if buffer.buffer.is_null() { w.image_info(&images) } else { w.buffer_info(&buffers) };
        unsafe { self.dev.update_descriptor_sets(&[w], &[]); }
    }
    fn fill(&mut self, set: vk::DescriptorSet, s: &Shader, t: &Things, sizes: &[u32]) {
        for (n, b) in s.bindings.iter().enumerate() {
            let (mut image, mut buffer) = (vk::DescriptorImageInfo::default().image_layout(vk::ImageLayout::GENERAL), vk::DescriptorBufferInfo::default());
            match b {
                Binding::Table => {
                    let mut table = vec![0u8; TABLE as usize];
                    for (slot, address) in &t.buffers { table[*slot as usize * 8..][..8].copy_from_slice(&address.to_le_bytes()); }
                    if !s.constants.is_empty() { let at = self.put(&s.constants); table[248..256].copy_from_slice(&at.to_le_bytes()); }
                    for (n, x) in sizes.iter().enumerate() { table[256 + n / 3 * 16 + n % 3 * 4..][..4].copy_from_slice(&x.to_le_bytes()); }
                    let at = self.put(&table);
                    buffer = vk::DescriptorBufferInfo { buffer: self.heap, offset: at - self.address, range: TABLE as u64 };
                }
                Binding::Texture { slot, .. } => image.image_view = t.textures[slot],
                Binding::Sampler { slot, .. } => image.sampler = t.samplers[slot],
                Binding::Fixed { bits, compare } => image.sampler = self.sampler(*bits, *compare),
            }
            self.write(set, n as u32, 0, kind(b), image, buffer);
        }
    }
    fn module(&self, s: &Shader) -> vk::ShaderModule { unsafe { self.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&s.code), None).unwrap() } }

    pub fn compute_pipeline(&self, s: &Shader, group: [u32; 3], room: &[(u32, u32)]) -> (vk::Pipeline, vk::PipelineLayout, [vk::DescriptorSetLayout; 3]) { unsafe {
        let layouts = [self.layout(s), self.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default(), None).unwrap(), self.lists()];
        let layout = self.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts), None).unwrap();
        let chosen: Vec<(u32, u32)> = group.iter().enumerate().map(|(n, &x)| (n as u32, x)).chain(room.iter().map(|&(slot, bytes)| (3 + slot, bytes / s.room.iter().find(|r| r.0 == slot).unwrap().1))).collect();
        let (entries, data): (Vec<_>, Vec<_>) = chosen.iter().enumerate().map(|(n, &(id, x))| (vk::SpecializationMapEntry { constant_id: id, offset: n as u32 * 4, size: 4 }, x.to_le_bytes())).unzip();
        let data = data.concat();
        let special = vk::SpecializationInfo::default().map_entries(&entries).data(&data);
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(self.module(s)).name(c"main").specialization_info(&special);
        (self.dev.create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)], None).unwrap()[0], layout, layouts)
    } }
    /// Runs groups of threads. `base`: which group is the first one.
    pub fn compute(&mut self, s: &Shader, t: &Things, group: [u32; 3], groups: [u32; 3], base: [u32; 3], room: &[(u32, u32)]) { unsafe {
        let (pipeline, layout, layouts) = self.compute_pipeline(s, group, room);
        let sets = layouts.map(|l| self.set(l));
        let whole = [0, 1, 2].map(|n| base[n] + groups[n]);
        let sizes: Vec<u32> = (0..3).map(|n| whole[n] * group[n]).chain(group).chain(whole).chain((0..3).map(|n| base[n] * group[n])).chain(base).collect();
        self.fill(sets[0], s, t, &sizes);
        for (n, v) in t.listed.0.iter().enumerate() { self.write(sets[2], 0, n as u32, vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorImageInfo::default().image_view(*v).image_layout(vk::ImageLayout::GENERAL), Default::default()); }
        for (n, x) in t.listed.1.iter().enumerate() { self.write(sets[2], 2, n as u32, vk::DescriptorType::SAMPLER, vk::DescriptorImageInfo::default().sampler(*x), Default::default()); }
        self.submit(|c| {
            self.dev.cmd_bind_pipeline(c, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.dev.cmd_bind_descriptor_sets(c, vk::PipelineBindPoint::COMPUTE, layout, 0, &sets, &[]);
            self.dev.cmd_dispatch(c, groups[0], groups[1], groups[2]);
        });
    } }

    /// Draws into cleared targets, with Metal's way up.
    pub fn draw(&mut self, d: &Drawing) { unsafe {
        let layouts = [self.layout(d.vertex.0), self.layout(d.fragment.0)];
        let layout = self.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts), None).unwrap();
        let stages = [(vk::ShaderStageFlags::VERTEX, d.vertex.0), (vk::ShaderStageFlags::FRAGMENT, d.fragment.0)].map(|(f, s)| vk::PipelineShaderStageCreateInfo::default().stage(f).module(self.module(s)).name(c"main"));
        let bindings = [vk::VertexInputBindingDescription { binding: 0, stride: d.stride, input_rate: vk::VertexInputRate::VERTEX }];
        let attributes: Vec<_> = d.attributes.iter().map(|&(location, format, offset)| vk::VertexInputAttributeDescription { location, binding: 0, format, offset }).collect();
        let input = if attributes.is_empty() { vk::PipelineVertexInputStateCreateInfo::default() } else { vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&bindings).vertex_attribute_descriptions(&attributes) };
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(d.topology);
        let area = vk::Rect2D { offset: Default::default(), extent: vk::Extent2D { width: d.size, height: d.size } };
        let (views, areas) = ([vk::Viewport { x: 0.0, y: d.size as f32, width: d.size as f32, height: -(d.size as f32), min_depth: 0.0, max_depth: 1.0 }], [area]);
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewports(&views).scissors(&areas);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0).front_face(vk::FrontFace::CLOCKWISE);
        let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let depth = vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_write_enable(true).depth_compare_op(vk::CompareOp::ALWAYS);
        let mix: Vec<_> = d.targets.iter().map(|_| vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)).collect();
        let mix = vk::PipelineColorBlendStateCreateInfo::default().attachments(&mix);
        let formats: Vec<_> = d.targets.iter().map(|t| t.0).collect();
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(vk::Format::D32_SFLOAT);
        let pipeline = self.dev.create_graphics_pipelines(vk::PipelineCache::null(), &[vk::GraphicsPipelineCreateInfo::default().stages(&stages).vertex_input_state(&input).input_assembly_state(&assembly).viewport_state(&viewport).rasterization_state(&raster).multisample_state(&samples).depth_stencil_state(&depth).color_blend_state(&mix).layout(layout).push_next(&mut rendering)], None).unwrap()[0];
        let sets = layouts.map(|l| self.set(l));
        self.fill(sets[0], d.vertex.0, d.vertex.1, &[]);
        self.fill(sets[1], d.fragment.0, d.fragment.1, &[]);
        let attach = |v: vk::ImageView| vk::RenderingAttachmentInfo::default().image_view(v).image_layout(vk::ImageLayout::GENERAL).load_op(vk::AttachmentLoadOp::CLEAR).store_op(vk::AttachmentStoreOp::STORE);
        let colors: Vec<_> = d.targets.iter().map(|t| attach(t.1)).collect();
        let deep = attach(d.depth);
        self.submit(|c| {
            self.dev.cmd_begin_rendering(c, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&colors).depth_attachment(&deep));
            self.dev.cmd_bind_pipeline(c, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.dev.cmd_bind_descriptor_sets(c, vk::PipelineBindPoint::GRAPHICS, layout, 0, &sets, &[]);
            if d.stride != 0 { self.dev.cmd_bind_vertex_buffers(c, 0, &[self.heap], &[d.vertices - self.address]); }
            self.dev.cmd_draw(c, d.count, d.instances.len() as u32, 0, d.instances.start);
            self.dev.cmd_end_rendering(c);
        });
    } }
}

fn kind(b: &Binding) -> vk::DescriptorType {
    match b { Binding::Table => vk::DescriptorType::UNIFORM_BUFFER, Binding::Texture { texture, .. } if texture.dim == rwsm_gpu::Dim::Buffer => if texture.storage { vk::DescriptorType::STORAGE_TEXEL_BUFFER } else { vk::DescriptorType::UNIFORM_TEXEL_BUFFER }, Binding::Texture { texture, .. } if texture.storage => vk::DescriptorType::STORAGE_IMAGE, Binding::Texture { .. } => vk::DescriptorType::SAMPLED_IMAGE, _ => vk::DescriptorType::SAMPLER }
}
