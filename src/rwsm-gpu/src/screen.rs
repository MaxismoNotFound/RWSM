//! The screen's picture on its way to the service: the GPU compares it with the one before and writes only the pixels that differ into the shared memory, so that neither side has to read all of it 180 times a second.
use crate::spirv::{op, place, Module};
use crate::vulkan::{Buffer, Vulkan, Where, Window};
use crate::{fail, Result};
use ash::vk;
use std::sync::Arc;

const PAGE: u64 = 4096;
/// Pixels that one group compares. Every GPU can do this many, and a page has four times as many.
const GROUP: u32 = 256;

/// The pages that a picture changed. The GPU has to be done with it.
pub struct Changed { pages: Arc<Buffer>, number: u32 }
impl Changed {
    /// A bit for each page from the picture's start on. A page that a later picture changed meanwhile counts too.
    pub fn bits(&self) -> impl Iterator<Item = bool> + '_ { self.pages.bytes().chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()).wrapping_sub(self.number) as i32 >= 0) }
}

/// `before`: the last picture. `to`: what the service reads. `pages`: for each page the number of the last picture that changed it.
pub struct Screen { vulkan: Arc<Vulkan>, set: vk::DescriptorSetLayout, layout: vk::PipelineLayout, pipeline: vk::Pipeline, before: Buffer, to: Buffer, pages: Arc<Buffer>, at: usize, number: u32 }

impl Screen {
    pub fn new(v: &Arc<Vulkan>, to: Window) -> Result<Screen> { unsafe {
        let (at, len) = (to.at as usize, to.len);
        if !len.is_multiple_of(PAGE) || len / 4 / GROUP as u64 > v.limits.max_compute_work_group_count[0] as u64 { fail!("a screen of {len} bytes") }
        let pages = Arc::new(Buffer::new(v, len / PAGE * 4, Where::Pc)?);
        let (before, to) = (Buffer::new(v, len, Where::Gpu)?, Buffer::on(v, to)?);
        let code = shader();
        let module = v.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(|e| v.wrong("the screen's shader", e))?;
        let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(40)];
        let picture = [vk::DescriptorSetLayoutBinding::default().descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(1).stage_flags(vk::ShaderStageFlags::COMPUTE)];
        let set = v.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&picture), None).unwrap_or_default();
        let layout = v.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[set]).push_constant_ranges(&push), None).unwrap_or_default();
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
        let made = v.dev.create_compute_pipelines(v.cache, &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)], None);
        v.dev.destroy_shader_module(module, None);
        match made {
            Ok(p) => Ok(Screen { vulkan: v.clone(), set, layout, pipeline: p[0], before, to, pages, at, number: 0 }),
            Err(e) => { v.dev.destroy_pipeline_layout(layout, None); v.dev.destroy_descriptor_set_layout(set, None); Err(v.wrong("the screen's pipeline", e.1)) }
        }
    } }

    /// Whether it writes to this memory.
    pub fn is_for(&self, to: &Window) -> bool { (self.at, self.to.len) == (to.at as usize, to.len) }

    /// For `show`.
    pub fn layout(&self) -> vk::DescriptorSetLayout { self.set }

    /// `picture`: a free list of `layout`; the picture's pixels as plain numbers; its size. Everything before this has to be done, and one of these at a time may be recorded: they are for the GPU in this order.
    pub fn show(&mut self, cmd: vk::CommandBuffer, (set, view, size): (vk::DescriptorSet, vk::ImageView, [u32; 2])) -> Result<Changed> {
        if size[0] as u64 * size[1] as u64 * 4 > self.to.len { fail!("a picture of {size:?} for a screen of {} bytes", self.to.len) }
        let d = &self.vulkan.dev;
        // The first one counts as changed everywhere.
        self.number = self.number.wrapping_add(1);
        let first = self.number == 1;
        let push: Vec<u8> = [self.before.address, self.to.address, self.pages.address].iter().flat_map(|a| a.to_le_bytes()).chain([self.number, first as u32, size[0], size[1]].iter().flat_map(|n| n.to_le_bytes())).collect();
        unsafe {
            let image = [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)];
            d.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&image)], &[]);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[set], &[]);
            d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            d.cmd_dispatch(cmd, (self.to.len / 4 / GROUP as u64) as u32, 1, 1);
        }
        Ok(Changed { pages: self.pages.clone(), number: self.number })
    }
}
impl Drop for Screen { fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_pipeline(self.pipeline, None); self.vulkan.dev.destroy_pipeline_layout(self.layout, None); self.vulkan.dev.destroy_descriptor_set_layout(self.set, None); } } }

/// For each pixel, in lines of the picture's width: `if (i / width < height && (now[i] != before[i] || first)) { to[i] = before[i] = now[i]; pages[i / 1024] = number; }`
fn shader() -> Vec<u32> {
    const PUSH: u32 = 9;
    let mut m = Module::default();
    m.capabilities.extend([1, 5347]);
    m.modes.push(vec![17, GROUP, 1, 1]);
    let (int, long, bool) = (m.int(32), m.int(64), m.bool());
    let three = m.vector(int, 3);
    let index = m.global(place::INPUT, three);
    m.decorate(index, 11, &[28]);   // the number of the thread among all
    let block = m.own_ty(op::TYPE_STRUCT, &[long, long, long, int, int, int, int]);
    m.decorate(block, 2, &[]);
    for (n, at) in [0, 8, 16, 24, 28, 32, 36].into_iter().enumerate() { m.decorate_member(block, n as u32, 35, &[at]); }
    let push = m.global(PUSH, block);
    let given = |m: &mut Module, n: u32, ty: u32| { let (n, p) = (m.u32(n), m.pointer(PUSH, ty)); let at = m.make(op::ACCESS_CHAIN, p, &[push, n]); m.make(op::LOAD, ty, &[at]) };
    let all = m.load(index);
    let i = m.make(op::EXTRACT, int, &[all, 0]);
    let pointer = m.pointer(place::ADDRESS, int);
    let word = |m: &mut Module, list: u32, i: u32| {
        let (from, i, four) = (given(m, list, long), m.make(op::U_CONVERT, long, &[i]), m.u64(4));
        let far = m.make(op::I_MUL, long, &[i, four]);
        let at = m.make(op::I_ADD, long, &[from, far]);
        m.make(op::U_TO_POINTER, pointer, &[at])
    };
    const ALIGNED: [u32; 2] = [2, 4];
    let (width, height) = (given(&mut m, 5, int), given(&mut m, 6, int));
    let y = m.make(op::U_DIV, int, &[i, width]);
    let lines = m.make(op::I_MUL, int, &[y, width]);
    let x = m.make(op::I_SUB, int, &[i, lines]);
    let inside = m.make(op::U_LESS, bool, &[y, height]);
    let (two, four) = (m.vector(int, 2), m.vector(int, 4));
    let kind = m.ty(op::TYPE_IMAGE, &[int, 1, 0, 0, 0, 1, 0]);
    let picture = m.global(place::CONSTANT, kind);
    (m.decorate(picture, 34, &[0]), m.decorate(picture, 33, &[0]));
    let (picture, at, level) = (m.load(picture), m.make(op::COMPOSITE, two, &[x, y]), m.u32(0));
    let texel = m.make(op::FETCH, four, &[picture, at, 2, level]);
    let new = m.make(op::EXTRACT, int, &[texel, 0]);
    let before = word(&mut m, 0, i);
    let old = m.make(op::LOAD, int, &[before, ALIGNED[0], ALIGNED[1]]);
    let (first, zero) = (given(&mut m, 4, int), m.u32(0));
    let (differs, first) = (m.make(op::I_NOT_EQUAL, bool, &[new, old]), m.make(op::I_NOT_EQUAL, bool, &[first, zero]));
    let write = m.make(op::LOGICAL_OR, bool, &[differs, first]);
    let write = m.make(op::LOGICAL_AND, bool, &[write, inside]);
    let (yes, end) = (m.id(), m.id());
    m.step(op::SELECTION_MERGE, &[end, 0]);
    m.step(op::BRANCH_CONDITIONAL, &[write, yes, end]);
    m.step(op::LABEL, &[yes]);
    let ten = m.u32(10);
    let page = m.make(op::SHIFT_RIGHT, int, &[i, ten]);
    let (to, mark, number) = (word(&mut m, 1, i), word(&mut m, 2, page), given(&mut m, 3, int));
    for (at, what) in [(before, new), (to, new), (mark, number)] { m.step(op::STORE, &[at, what, ALIGNED[0], ALIGNED[1]]); }
    m.step(op::BRANCH, &[end]);
    m.step(op::LABEL, &[end]);
    m.step(op::RETURN, &[]);
    m.finish(5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vulkan::{Image, Look};
    use crate::state::Texture;

    /// On each GPU of this PC: the memory gets what differs and nothing else, and the right pages are named.
    #[test]
    fn writes_only_what_differs() {
        const PAGES: usize = 40;
        // Lines that don't end with a page; behind the last one some memory is left.
        const SIZE: [u32; 2] = [1000, 40];
        for v in Vulkan::all().0 { unsafe {
            let room = Box::leak(vec![0u8; (PAGES + 1) * PAGE as usize].into_boxed_slice());
            let shared = room.as_mut_ptr().add(room.as_ptr().align_offset(PAGE as usize)).cast::<u32>();
            let mut s = Screen::new(&v, Window { at: shared.cast(), len: PAGES as u64 * PAGE, writable: true, keep: Box::new(()) }).unwrap();
            let pool = v.dev.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(v.family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).unwrap();
            let cmd = v.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: 1 }];
            let lists = v.dev.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None).unwrap();
            let set = v.dev.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(lists).set_layouts(&[s.layout()])).unwrap()[0];
            let image = Image::new(&v, &Texture { kind: 2, format: 80, usage: 1, size: [SIZE[0], SIZE[1], 1], levels: 1, samples: 1, layers: 1, private: false }, true).unwrap();
            let view = image.look(Look { kind: vk::ImageViewType::TYPE_2D, format: 53, aspect: vk::ImageAspectFlags::empty(), levels: (0, 1), slices: (0, 1), usage: vk::ImageUsageFlags::SAMPLED }).unwrap();
            let pixels = Buffer::new(&v, SIZE[0] as u64 * SIZE[1] as u64 * 4, Where::Both).unwrap();
            // The picture is all `color`, but for one pixel.
            let mut show = |color: u32, other: (u64, u32)| {
                pixels.write(0, &color.to_le_bytes().repeat((SIZE[0] * SIZE[1]) as usize));
                pixels.write(other.0 * 4, &other.1.to_le_bytes());
                v.dev.begin_command_buffer(cmd, &Default::default()).unwrap();
                let barrier = |from, to| {
                    let b = [vk::ImageMemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).src_access_mask(vk::AccessFlags2::MEMORY_WRITE).dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE).old_layout(from).new_layout(to).image(image.raw).subresource_range(image.whole())];
                    v.dev.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
                };
                barrier(vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL);
                let all = vk::BufferImageCopy::default().image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1)).image_extent(vk::Extent3D { width: SIZE[0], height: SIZE[1], depth: 1 });
                v.dev.cmd_copy_buffer_to_image(cmd, pixels.raw, image.raw, vk::ImageLayout::GENERAL, &[all]);
                barrier(vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL);
                let changed = s.show(cmd, (set, view, SIZE)).unwrap();
                v.dev.end_command_buffer(cmd).unwrap();
                v.dev.queue_submit(v.queue, &[vk::SubmitInfo::default().command_buffers(&[cmd])], vk::Fence::null()).unwrap();
                v.dev.queue_wait_idle(v.queue).unwrap();
                changed
            };
            let named = |c: &Changed| c.bits().enumerate().filter(|b| b.1).map(|b| b.0).collect::<Vec<_>>();
            shared.add(40_500).write_volatile(5);
            let first = show(0x8040_2010, (0, 0));
            assert_eq!((named(&first).len(), shared.add(1).read_volatile()), (PAGES, 0x8040_2010), "{}", v.name);
            let first = show(0, (0, 0));
            assert_eq!(named(&first).len(), PAGES, "{}", v.name);
            // What the service's side of the memory holds stays where the picture is the same.
            shared.add(5000).write_volatile(77);
            let second = show(0, (3 * 1024 + 1023, 9));
            assert_eq!((named(&second), shared.add(3 * 1024 + 1023).read_volatile(), shared.add(5000).read_volatile()), (vec![3], 9, 77), "{}", v.name);
            assert_eq!(named(&show(0, (3 * 1024 + 1023, 9))), [0; 0], "{}", v.name);
            let last = show(0, (39 * 1024, 8));
            assert_eq!((named(&last), named(&second)), (vec![3, 39], vec![3, 39]), "{}", v.name);   // the pixel in page 3 is as before again
            assert_eq!([3 * 1024 + 1023, 39 * 1024].map(|i| shared.add(i).read_volatile()), [0, 8]);
            assert_eq!(shared.add(40_500).read_volatile(), 5);
            v.dev.destroy_descriptor_pool(lists, None);
            v.dev.destroy_command_pool(pool, None);
        } }
    }
}
