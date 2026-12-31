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

/// `now`: the picture. `before`: the last one. `to`: what the service reads. `pages`: for each page the number of the last picture that changed it.
pub struct Screen { vulkan: Arc<Vulkan>, layout: vk::PipelineLayout, pipeline: vk::Pipeline, now: Buffer, before: Buffer, to: Buffer, pages: Arc<Buffer>, at: usize, number: u32 }

impl Screen {
    pub fn new(v: &Arc<Vulkan>, to: Window) -> Result<Screen> { unsafe {
        let (at, len) = (to.at as usize, to.len);
        if !len.is_multiple_of(PAGE) || len / 4 / GROUP as u64 > v.limits.max_compute_work_group_count[0] as u64 { fail!("a screen of {len} bytes") }
        let pages = Arc::new(Buffer::new(v, len / PAGE * 4, Where::Pc)?);
        let (now, before, to) = (Buffer::new(v, len, Where::Gpu)?, Buffer::new(v, len, Where::Gpu)?, Buffer::on(v, to)?);
        let code = shader();
        let module = v.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(|e| v.wrong("the screen's shader", e))?;
        let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(40)];
        let layout = v.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&push), None).unwrap_or_default();
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
        let made = v.dev.create_compute_pipelines(v.cache, &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)], None);
        v.dev.destroy_shader_module(module, None);
        match made {
            Ok(p) => Ok(Screen { vulkan: v.clone(), layout, pipeline: p[0], now, before, to, pages, at, number: 0 }),
            Err(e) => { v.dev.destroy_pipeline_layout(layout, None); Err(v.wrong("the screen's pipeline", e.1)) }
        }
    } }

    /// Whether it writes to this memory.
    pub fn is_for(&self, to: &Window) -> bool { (self.at, self.to.len) == (to.at as usize, to.len) }

    /// `fill` puts the picture into a buffer. Everything before this has to be done, and one of these at a time may be recorded: they are for the GPU in this order.
    pub fn show(&mut self, cmd: vk::CommandBuffer, fill: impl FnOnce(vk::Buffer)) -> Changed {
        let d = &self.vulkan.dev;
        // The first one counts as changed everywhere.
        self.number = self.number.wrapping_add(1);
        let first = self.number == 1;
        let push: Vec<u8> = [self.now.address, self.before.address, self.to.address, self.pages.address].iter().flat_map(|a| a.to_le_bytes()).chain([self.number, first as u32].iter().flat_map(|n| n.to_le_bytes())).collect();
        let filled = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER).src_access_mask(vk::AccessFlags2::TRANSFER_WRITE).dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER).dst_access_mask(vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE)];
        unsafe {
            fill(self.now.raw);
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&filled));
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            d.cmd_dispatch(cmd, (self.to.len / 4 / GROUP as u64) as u32, 1, 1);
        }
        Changed { pages: self.pages.clone(), number: self.number }
    }
}
impl Drop for Screen { fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_pipeline(self.pipeline, None); self.vulkan.dev.destroy_pipeline_layout(self.layout, None); } } }

/// For each pixel: `if (now[i] != before[i] || first) { to[i] = before[i] = now[i]; pages[i / 1024] = number; }`
fn shader() -> Vec<u32> {
    const PUSH: u32 = 9;
    let mut m = Module::default();
    m.capabilities.extend([1, 5347]);
    m.modes.push(vec![17, GROUP, 1, 1]);
    let (int, long, bool) = (m.int(32), m.int(64), m.bool());
    let three = m.vector(int, 3);
    let index = m.global(place::INPUT, three);
    m.decorate(index, 11, &[28]);   // the number of the thread among all
    let block = m.own_ty(op::TYPE_STRUCT, &[long, long, long, long, int, int]);
    m.decorate(block, 2, &[]);
    for (n, at) in [0, 8, 16, 24, 32, 36].into_iter().enumerate() { m.decorate_member(block, n as u32, 35, &[at]); }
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
    let (now, before) = (word(&mut m, 0, i), word(&mut m, 1, i));
    let (new, old) = (m.make(op::LOAD, int, &[now, ALIGNED[0], ALIGNED[1]]), m.make(op::LOAD, int, &[before, ALIGNED[0], ALIGNED[1]]));
    let (first, zero) = (given(&mut m, 5, int), m.u32(0));
    let (differs, first) = (m.make(op::I_NOT_EQUAL, bool, &[new, old]), m.make(op::I_NOT_EQUAL, bool, &[first, zero]));
    let write = m.make(op::LOGICAL_OR, bool, &[differs, first]);
    let (yes, end) = (m.id(), m.id());
    m.step(op::SELECTION_MERGE, &[end, 0]);
    m.step(op::BRANCH_CONDITIONAL, &[write, yes, end]);
    m.step(op::LABEL, &[yes]);
    let ten = m.u32(10);
    let page = m.make(op::SHIFT_RIGHT, int, &[i, ten]);
    let (to, mark, number) = (word(&mut m, 2, i), word(&mut m, 3, page), given(&mut m, 4, int));
    for (at, what) in [(before, new), (to, new), (mark, number)] { m.step(op::STORE, &[at, what, ALIGNED[0], ALIGNED[1]]); }
    m.step(op::BRANCH, &[end]);
    m.step(op::LABEL, &[end]);
    m.step(op::RETURN, &[]);
    m.finish(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On each GPU of this PC: the memory gets what differs and nothing else, and the right pages are named.
    #[test]
    fn writes_only_what_differs() {
        const PAGES: usize = 40;
        for v in Vulkan::all().0 { unsafe {
            let room = Box::leak(vec![0u8; (PAGES + 1) * PAGE as usize].into_boxed_slice());
            let shared = room.as_mut_ptr().add(room.as_ptr().align_offset(PAGE as usize)).cast::<u32>();
            let mut s = Screen::new(&v, Window { at: shared.cast(), len: PAGES as u64 * PAGE, writable: true, keep: Box::new(()) }).unwrap();
            let pool = v.dev.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(v.family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).unwrap();
            let cmd = v.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
            // The picture is all `color`, but for one pixel.
            let mut show = |color: u32, other: (u64, u32)| {
                v.dev.begin_command_buffer(cmd, &Default::default()).unwrap();
                let changed = s.show(cmd, |b| {
                    v.dev.cmd_fill_buffer(cmd, b, 0, vk::WHOLE_SIZE, color);
                    let after = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER).src_access_mask(vk::AccessFlags2::TRANSFER_WRITE).dst_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER).dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
                    v.dev.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&after));
                    v.dev.cmd_fill_buffer(cmd, b, other.0 * 4, 4, other.1);
                });
                v.dev.end_command_buffer(cmd).unwrap();
                v.dev.queue_submit(v.queue, &[vk::SubmitInfo::default().command_buffers(&[cmd])], vk::Fence::null()).unwrap();
                v.dev.queue_wait_idle(v.queue).unwrap();
                changed
            };
            let named = |c: &Changed| c.bits().enumerate().filter(|b| b.1).map(|b| b.0).collect::<Vec<_>>();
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
            v.dev.destroy_command_pool(pool, None);
        } }
    }
}
