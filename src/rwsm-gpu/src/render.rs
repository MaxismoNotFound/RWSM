//! Does the Mac's drawing work on the PC's GPU. This part keeps the Mac's objects as Vulkan's and brings their content across; `draw` does passes, `copy` copies.
//! Buffers that the Mac can see are used right where they are in its memory: macOS doesn't say when a program writes into one. Textures have a copy on the GPU, in its own order, and macOS says when to bring it up to date.
//! Everything runs on one thread, in the order the commands come. Whatever doesn't fit costs one line in the log and that command.
use crate::copy::region;
use crate::pipeline::{self, Library, Sampling};
use crate::times::{self, Stage};
use crate::screen::{Changed, Screen};
use crate::state::{Depth, Layout, Level, Object, Sampler, Texture, Thing, View};
use crate::vulkan::{Buffer, Image, Look, Vulkan, Where, Window, GENERAL};
use crate::work::{name, Pass, Piece, Work};
use crate::{fail, Result};
use ash::vk;
use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The Mac's side: its tasks' objects and memory. All answers come from macOS.
pub trait Mac {
    /// All objects of a task, by number: kind and length of the description, and where it is. 0: none.
    fn list(&self, task: u32) -> Vec<(u32, u64)>;
    fn object(&self, task: u32, number: u32) -> Option<Object>;
    fn read(&self, task: u32, at: u64, len: u64) -> Option<Vec<u8>>;
    /// The same into memory that is there. False: it can't be read.
    fn copy(&self, task: u32, at: u64, to: &mut [u8]) -> bool { self.read(task, at, to.len() as u64).map(|b| to.copy_from_slice(&b)).is_some() }
    /// Where it lies in the Mac's memory: addresses and lengths. None: the GPU may not write there.
    fn parts(&self, task: u32, at: u64, len: u64) -> Option<Vec<(u64, u64)>>;
    /// Whole pages, side by side in this process.
    fn window(&self, task: u32, at: u64, len: u64) -> Option<Window>;
}

/// Pictures in more parts than this are copied. A window needs several calls of Windows for each part: 2 us at best, but many times that while Windows makes room in memory, and all other commands wait meanwhile. A large picture has over 100,000 parts.
const PARTS: usize = 64;

/// What the GPU gives back to memory that isn't mapped. `rows`: the bytes that are its own, in order; the Mac may be writing to those beside them.
struct Late { value: u64, from: Arc<Buffer>, rows: Vec<(u64, u64)>, parts: Vec<(u64, u64)> }
impl Late {
    fn give(&self, put: &dyn Fn(u64, &[u8])) {
        let (bytes, mut parts, mut start) = (self.from.bytes(), self.parts.iter().peekable(), 0);
        for &(mut at, len) in &self.rows {
            let end = at + len;
            while at < end {
                let Some(&&(place, size)) = parts.peek() else { return };
                if start + size <= at { start += size; parts.next(); continue; }
                let n = (start + size).min(end) - at;
                if let Some(b) = bytes.get(at as usize..(at + n) as usize) { put(place + at - start, b); }
                at += n;
            }
        }
    }
}
type Lates = Arc<Mutex<VecDeque<Arc<Late>>>>;

/// The end of some work on the GPU.
#[derive(Clone)]
pub struct Ticket { vulkan: Arc<Vulkan>, value: u64, late: Lates }
impl Ticket {
    /// Waits for it and puts what the GPU gives back into the Mac's memory. Only one thread may do this.
    pub fn wait(&self, put: &dyn Fn(u64, &[u8])) {
        self.done();
        loop {
            // It stays in the list until it is there, for work that needs it meanwhile.
            let Some(l) = self.late.lock().unwrap().front().filter(|l| l.value <= self.value).cloned() else { return };
            if !self.vulkan.lost.load(Relaxed) { l.give(put); }
            self.late.lock().unwrap().pop_front();
        }
    }
    /// A GPU that is gone finishes nothing more, so that ends the wait too.
    fn done(&self) {
        let (one, value) = ([self.vulkan.done], [self.value]);
        while !self.vulkan.lost.load(Relaxed) {
            match unsafe { self.vulkan.dev.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&one).values(&value), 1_000_000_000) } { Ok(()) => return, Err(vk::Result::TIMEOUT) => {} Err(e) => { self.vulkan.wrong("waiting for the GPU", e); return; } }
        }
    }
}

/// Where a texture's content is on the Mac's side.
pub enum Home {
    /// Only the GPU has it.
    None,
    /// `shared`: the number of a picture that programs share, and the plane. The window is made when it is needed.
    Mac { task: u32, layout: Layout, shared: Option<(u32, u32)>, window: Mutex<Option<Arc<Buffer>>> },
    /// In a buffer: its object, with its task.
    Buffer { task: u32, buffer: u32, layout: Layout },
}
/// A texture. `old`: the Mac has newer content. `drawn`: the GPU has. `made`: it is ready for Vulkan. `turn`: the part of the work for which it was last read from its buffer.
pub struct Pic { pub image: Image, home: Home, old: AtomicBool, drawn: AtomicBool, made: AtomicBool, turn: AtomicU64 }

/// Lines of a buffer as a texture.
pub struct Texels { vulkan: Arc<Vulkan>, buffer: Arc<Buffer>, pub raw: vk::BufferView }
impl Drop for Texels { fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_buffer_view(self.raw, None); } } }

/// An object of the Mac's as it is kept here.
#[derive(Clone)]
pub enum Kept { Buffer(Arc<Buffer>), Texture(Arc<Pic>, u16), Texels(Arc<Texels>), View(View), Sampler(Sampler), Depth(Depth), Render(Arc<pipeline::Render>), Compute(Arc<pipeline::Compute>), Nothing }
/// `copied`: a buffer that the GPU may only read, so it has a copy instead of the Mac's memory. `turn`: the work for which it was last compared with macOS's description.
struct Slot { object: Object, what: Kept, copied: bool, turn: u64 }

/// A texture and the part of it that a view shows.
#[derive(Clone)]
pub struct Seen { pub pic: Arc<Pic>, pub format: u16, pub kind: u8, pub levels: (u32, u32), pub slices: (u32, u32) }

/// What the GPU needs for one piece of work, until it is done with it.
pub struct Frame { vulkan: Arc<Vulkan>, pool: vk::CommandPool, pub cmd: vk::CommandBuffer, sets: Vec<vk::DescriptorPool>, sets_used: usize, blocks: Vec<Buffer>, blocks_used: usize, at: u64, pub queries: vk::QueryPool, pub asked: u32, /// When the GPU began and ended, only while times are taken.
    clock: vk::QueryPool, hold: HashMap<usize, Arc<dyn Any + Send + Sync>>, value: u64 }
/// Memory for what a frame writes, in blocks of this size.
const BLOCK: u64 = 1 << 20;
pub const QUERIES: u32 = 512;
/// Most pieces of work in one list of commands, and how long the first one may wait for the others. Giving a list to the GPU takes longer than most pieces do: a picture with glass has over 100 of them.
const TOGETHER: (u32, Duration) = (32, Duration::from_micros(150));

impl Frame {
    fn new(v: &Arc<Vulkan>) -> Result<Frame> { unsafe {
        let wrong = |e| v.wrong("a list of commands", e);
        let mut f = Frame { vulkan: v.clone(), pool: v.dev.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(v.family), None).map_err(wrong)?, cmd: Default::default(), sets: vec![], sets_used: 0, blocks: vec![], blocks_used: 0, at: BLOCK, queries: Default::default(), asked: 0, clock: Default::default(), hold: HashMap::new(), value: 0 };
        f.cmd = v.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(f.pool).command_buffer_count(1)).map_err(wrong)?[0];
        f.queries = v.dev.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::OCCLUSION).query_count(QUERIES), None).map_err(wrong)?;
        if times::on() { f.clock = v.dev.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(2), None).map_err(wrong)?; }
        Ok(f)
    } }
    fn start(&mut self) -> Result<()> { unsafe {
        let v = &self.vulkan;
        self.hold.clear();
        (self.sets_used, self.blocks_used, self.at, self.asked) = (0, 0, BLOCK, 0);
        for s in &self.sets { let _ = v.dev.reset_descriptor_pool(*s, Default::default()); }
        v.dev.reset_query_pool(self.queries, 0, QUERIES);
        v.dev.reset_command_pool(self.pool, Default::default()).and_then(|_| v.dev.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))).map_err(|e| v.wrong("a list of commands", e))?;
        if self.clock != vk::QueryPool::null() { v.dev.reset_query_pool(self.clock, 0, 2); v.dev.cmd_write_timestamp2(self.cmd, vk::PipelineStageFlags2::TOP_OF_PIPE, self.clock, 0); }
        Ok(())
    } }
    /// The GPU is done with it.
    fn count(&self) {
        let mut t = [0u64; 2];
        if self.clock != vk::QueryPool::null() && unsafe { self.vulkan.dev.get_query_pool_results(self.clock, 0, &mut t, vk::QueryResultFlags::TYPE_64) }.is_ok() { times::add(Stage::Gpu, (t[1].saturating_sub(t[0]) as f64 * self.vulkan.limits.timestamp_period as f64) as u64); }
    }

    /// Room for bytes that the GPU reads: buffer, offset. What needs more than a block gets its own buffer.
    pub fn put(&mut self, bytes: &[u8]) -> Result<(vk::Buffer, u64)> {
        let len = bytes.len() as u64;
        if len > BLOCK { return Ok((self.large(len, |to| { to.copy_from_slice(bytes); true })?, 0)); }
        let mut at = self.at.next_multiple_of(256);
        if at + len > BLOCK {
            if self.blocks_used == self.blocks.len() { self.blocks.push(Buffer::new(&self.vulkan, BLOCK, Where::Both)?); }
            (self.blocks_used, at) = (self.blocks_used + 1, 0);
        }
        self.at = at + len;
        let b = &self.blocks[self.blocks_used - 1];
        b.write(at, bytes);
        Ok((b.raw, at))
    }

    /// A buffer in the PC's memory with this content.
    fn large(&mut self, len: u64, fill: impl FnOnce(&mut [u8]) -> bool) -> Result<vk::Buffer> {
        let mut b = Buffer::new(&self.vulkan, len, Where::Pc)?;
        if !fill(b.bytes_mut()) { fail!("{} KB that aren't in the Mac's memory", len >> 10) }
        let b = Arc::new(b);
        self.hold(&b);
        Ok(b.raw)
    }

    pub fn set(&mut self, layout: vk::DescriptorSetLayout) -> Result<vk::DescriptorSet> { unsafe {
        let layouts = [layout];
        loop {
            let new = self.sets_used == self.sets.len();
            if new {
                use vk::DescriptorType as T;
                let sizes = [(T::UNIFORM_BUFFER, 512), (T::SAMPLED_IMAGE, 2048), (T::STORAGE_IMAGE, 512), (T::SAMPLER, 2048), (T::UNIFORM_TEXEL_BUFFER, 256), (T::STORAGE_TEXEL_BUFFER, 256)].map(|(ty, descriptor_count)| vk::DescriptorPoolSize { ty, descriptor_count });
                self.sets.push(self.vulkan.dev.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(512).pool_sizes(&sizes), None).map_err(|e| self.vulkan.wrong("lists of textures", e))?);
            }
            match self.vulkan.dev.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.sets[self.sets_used]).set_layouts(&layouts)) {
                Ok(s) => return Ok(s[0]),
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) if !new => self.sets_used += 1,
                Err(e) => return Err(self.vulkan.wrong("a list of textures", e)),
            }
        }
    } }

    /// Keeps something until the GPU is done.
    pub fn hold<T: Any + Send + Sync>(&mut self, a: &Arc<T>) { self.hold.entry(Arc::as_ptr(a) as usize).or_insert_with(|| a.clone()); }
}
impl Drop for Frame { fn drop(&mut self) { unsafe { let d = &self.vulkan.dev; d.destroy_command_pool(self.pool, None); d.destroy_query_pool(self.queries, None); d.destroy_query_pool(self.clock, None); for s in &self.sets { d.destroy_descriptor_pool(*s, None); } } } }

enum Job { Render(Arc<pipeline::Render>), Compute(Arc<pipeline::Compute>) }

pub struct Renderer {
    pub vulkan: Arc<Vulkan>, folder: Option<PathBuf>, kept: HashMap<(u32, u32), Slot>, /** Shared pictures, one for each plane and size in which they are used. */ pictures: HashMap<u32, (Object, Vec<Arc<Pic>>)>, samplers: HashMap<Sampling, Arc<pipeline::Sampler>>, zeros: Arc<Buffer>,
    flying: VecDeque<Frame>, spare: Vec<Frame>, last: u64, turn: u64, open: HashMap<u32, crate::draw::Open>, lists: HashMap<u32, Vec<(u32, u64)>>, jobs: Sender<Job>, said: HashSet<String>, say: Box<dyn Fn(&str) + Send>, gone: Option<Instant>, /// Where the screen's picture goes.
    screen: Option<Arc<Mutex<Screen>>>, /// What the GPU gives back and isn't in the Mac's memory yet.
    late: Lates, /// The list that is being written, with how many pieces of work, and since when.
    now: Option<(Frame, u32, Instant)>,
}

fn zeros(v: &Arc<Vulkan>) -> Result<Arc<Buffer>> { let b = Buffer::new(v, 65536, Where::Both)?; b.write(0, &[0; 65536]); Ok(Arc::new(b)) }

impl Renderer {
    /// `folder`: where translated shaders are kept. `say`: takes the lines for the log.
    pub fn new(vulkan: Arc<Vulkan>, folder: Option<PathBuf>, say: Box<dyn Fn(&str) + Send>) -> Result<Renderer> {
        let (jobs, take) = channel::<Job>();
        let take = Arc::new(Mutex::new(take));
        for _ in 0..4 {
            let take = take.clone();
            // They end with the renderer.
            std::thread::Builder::new().name("pipelines".into()).spawn(move || loop { let Ok(job) = ({ take.lock().unwrap().recv() }) else { return }; match job { Job::Render(p) => p.prepare(), Job::Compute(p) => { p.parts(); } } }).map_err(|e| e.to_string())?;
        }
        Ok(Renderer { zeros: zeros(&vulkan)?, vulkan, folder, kept: HashMap::new(), pictures: HashMap::new(), samplers: HashMap::new(), flying: VecDeque::new(), spare: vec![], last: 0, turn: 0, open: HashMap::new(), lists: HashMap::new(), jobs, said: HashSet::new(), say, gone: None, screen: None, late: Default::default(), now: None })
    }

    /// One line in the log, the first time.
    pub fn say(&mut self, text: String) { if self.said.len() < 500 && !self.said.contains(&text) { (self.say)(&text); self.said.insert(text); } }

    /// All work so far. It is only done after `send`.
    pub fn ticket(&self) -> Ticket { Ticket { vulkan: self.vulkan.clone(), value: self.last + self.now.is_some() as u64, late: self.late.clone() } }

    /// Does this work. It is on its way to the GPU at the latest after `send`, which has to follow when nothing more comes at once.
    pub fn work(&mut self, mac: &dyn Mac, work: &Work) {
        for u in work.uses.iter().filter(|u| u.changed) { self.changed(work.task, u.object); }
        self.go(mac, work.task, |g| {
            for u in work.uses.iter().filter(|u| u.changed) { if let Err(e) = g.renew(u.object, false) { g.r.say(e); } }
            for &(at, len) in &work.pieces {
                let Some(bytes) = g.mac.read(work.task, at, len) else { g.r.say(format!("drawing work of task {} isn't in its memory", work.task)); continue };
                let words: Vec<u32> = crate::state::words(&bytes).collect();
                let Some(piece) = Piece::read(&words) else { g.r.say(format!("drawing work of task {} can't be read", work.task)); continue };
                g.piece(&piece);
            }
            g.outside();
            for u in work.uses.iter().filter(|u| u.wanted) { if let Err(e) = g.renew(u.object, true) { g.r.say(e); } }
        });
        let wanted: Vec<u32> = work.uses.iter().filter(|u| u.wanted).map(|u| u.object).collect();
        if !wanted.is_empty() { self.show(mac, work.task, &wanted); }
    }

    /// Work that does nothing. Without any for a little more than 200 ms, Intel's GPU falls asleep and then needs 0.4 s for the next one.
    pub fn stay_awake(&mut self, mac: &dyn Mac) { self.go(mac, 0, |_| {}); }

    fn go(&mut self, mac: &dyn Mac, task: u32, what: impl FnOnce(&mut Go)) {
        // The counter of a GPU that is gone jumps to its end.
        if self.now.is_none() && unsafe { self.vulkan.dev.get_semaphore_counter_value(self.vulkan.done) }.map_or(true, |n| n > self.last) { self.vulkan.lost.store(true, Relaxed); }
        if self.vulkan.lost.load(Relaxed) && !self.recover() { return; }
        self.turn += 1;
        let (frame, works, since) = match self.now.take() { Some(n) => n, None => match self.frame() { Ok(f) => (f, 0, Instant::now()), Err(e) => return self.say(e) } };
        let mut g = Go { v: self.vulkan.clone(), r: self, mac, f: frame, task, drawing: false, unsettled: true, query: None, asked: vec![], back: vec![], late: vec![] };
        let start = times::start();
        what(&mut g);
        g.outside();
        let (f, late) = (g.f, g.late);
        times::end(Stage::Record, start);
        self.late.lock().unwrap().extend(late.into_iter().map(|l| Arc::new(Late { value: self.last + 1, ..l })));
        let full = works + 1 >= TOGETHER.0 || since.elapsed() >= TOGETHER.1 || f.asked > 0;   // each piece of work may count pixels `QUERIES` times
        self.now = Some((f, works + 1, since));
        if full { self.send(); }
    }

    /// Gives the GPU what is ready.
    pub fn send(&mut self) {
        let Some((f, ..)) = self.now.take() else { return };
        // Its tickets would never be done, so this GPU counts as gone.
        if let Err(e) = self.submit(f) { self.vulkan.lost.store(true, Relaxed); self.say(e); }
    }

    fn frame(&mut self) -> Result<Frame> {
        let done = unsafe { self.vulkan.dev.get_semaphore_counter_value(self.vulkan.done) }.map_err(|e| self.vulkan.wrong("the GPU", e))?;
        while self.flying.front().is_some_and(|f| f.value <= done) { let f = self.flying.pop_front().unwrap(); f.count(); self.spare.push(f); }
        // Never too much ahead of the GPU.
        if self.flying.len() >= 64 { let f = self.flying.pop_front().unwrap(); Ticket { vulkan: self.vulkan.clone(), value: f.value, late: Default::default() }.done(); f.count(); self.spare.push(f); }
        for f in &mut self.spare { f.hold.clear(); }
        self.spare.truncate(16);
        let mut f = match self.spare.pop() { Some(f) => f, None => Frame::new(&self.vulkan)? };
        f.start()?;
        Ok(f)
    }

    fn submit(&mut self, mut f: Frame) -> Result<()> { unsafe {
        let (v, start) = (self.vulkan.clone(), times::start());
        // What the GPU wrote is there for the Mac when the ticket says that it's done.
        let see = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).src_access_mask(vk::AccessFlags2::MEMORY_WRITE).dst_stage_mask(vk::PipelineStageFlags2::HOST).dst_access_mask(vk::AccessFlags2::HOST_READ)];
        v.dev.cmd_pipeline_barrier2(f.cmd, &vk::DependencyInfo::default().memory_barriers(&see));
        if f.clock != vk::QueryPool::null() { v.dev.cmd_write_timestamp2(f.cmd, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, f.clock, 1); }
        v.dev.end_command_buffer(f.cmd).map_err(|e| v.wrong("a list of commands", e))?;
        f.value = self.last + 1;
        let (lists, signals) = ([vk::CommandBufferSubmitInfo::default().command_buffer(f.cmd)], [vk::SemaphoreSubmitInfo::default().semaphore(v.done).value(f.value).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)]);
        v.dev.queue_submit2(v.queue, &[vk::SubmitInfo2::default().command_buffer_infos(&lists).signal_semaphore_infos(&signals)], vk::Fence::null()).map_err(|e| v.wrong("work for the GPU", e))?;
        times::end(Stage::Submit, start);
        self.last = f.value;
        self.flying.push_back(f);
        Ok(())
    } }

    /// The PC's GPU is gone: its driver crashed or was updated, or a shader hung. What only the GPU had is lost, the rest comes from the Mac's memory again.
    fn recover(&mut self) -> bool {
        // Windows needs a moment for the driver, and macOS goes on without a picture until then.
        if self.gone.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) { return false; }
        self.gone = Some(Instant::now());
        self.said.clear();
        self.say(format!("the GPU was lost: {}", self.vulkan.name));
        // Only a GPU that is really gone can say why.
        let (why, places) = if unsafe { self.vulkan.dev.device_wait_idle() } == Err(vk::Result::ERROR_DEVICE_LOST) { self.vulkan.fault() } else { Default::default() };
        if !why.is_empty() { self.say(why); }
        for at in places {
            let before = self.kept.iter().filter_map(|(k, s)| match &s.what { Kept::Buffer(b) if b.address <= at => Some((at - b.address, b.len, k)), _ => None }).min();
            self.say(format!("something wrong was done at address {at:#x}{}", before.map_or(String::new(), |(past, len, k)| format!(": {past:#x} from the start of buffer {} of task {}, which has {len:#x} bytes", k.1, k.0))));
        }
        (self.screen, self.late, self.now) = (None, Default::default(), None);
        (self.flying.clear(), self.spare.clear(), self.kept.clear(), self.pictures.clear(), self.samplers.clear(), self.open.clear(), self.lists.clear());
        let (all, why) = Vulkan::all();
        let Some(v) = all.iter().find(|v| v.name == self.vulkan.name).or(all.first()).cloned() else { self.say(format!("no GPU: {}", why.join("; "))); return false };
        match zeros(&v) { Ok(z) => self.zeros = z, Err(e) => { self.say(e); return false } }
        (self.vulkan, self.last, self.gone) = (v, 0, None);
        self.say(format!("starts again on {}", self.vulkan.name));
        true
    }

    /// The Mac has written to an object.
    pub fn changed(&mut self, task: u32, number: u32) {
        if let Some((_, all)) = self.pictures.get(&number).filter(|_| task == 0) { for p in all { p.old.store(true, Relaxed); } return; }
        let copied = match self.kept.get(&(task, number)) {
            // A shared picture is on the GPU once for all programs, so the first use by one of them says nothing about its content.
            Some(Slot { what: Kept::Texture(p, _), .. }) => { if matches!(p.home, Home::Mac { shared: None, .. }) { p.old.store(true, Relaxed); } false }
            Some(s) => s.copied,
            None => false,
        };
        if copied { self.kept.remove(&(task, number)); }
    }

    /// The Mac wants to see what the GPU drew: brings it into its memory. That is done when the ticket is.
    pub fn show(&mut self, mac: &dyn Mac, task: u32, numbers: &[u32]) {
        let mut pics: Vec<_> = numbers.iter().flat_map(|&n| if task == 0 { self.pictures.get(&n).map_or(vec![], |p| p.1.clone()) } else { match self.kept.get(&(task, n)).map(|s| &s.what) { Some(Kept::Texture(p, _)) => vec![p.clone()], _ => vec![] } }).collect();
        pics.retain(|p| p.drawn.load(Relaxed) && !p.old.load(Relaxed) && matches!(p.home, Home::Mac { .. }));
        if pics.is_empty() { return; }
        self.go(mac, task, |g| for p in pics { match g.bring(&p, true) { Ok(()) => p.drawn.store(false, Relaxed), Err(e) => g.r.say(e) } });
    }

    /// Copies a shared picture into this memory, line after line with 4 bytes per pixel (blue, green, red, any): the screen's. Gives the pages that change. None: it can't. It is there when the ticket is done.
    pub fn screen(&mut self, mac: &dyn Mac, number: u32, to: Window) -> Option<Changed> {
        let mut done = None;
        self.go(mac, 0, |g| match g.screen(number, to) { Ok(c) => done = Some(c), Err(e) => g.r.say(format!("the screen: {e}")) });
        done
    }

    /// This memory goes away. What uses it has to be done with first: that's the ticket's.
    pub fn unmapped(&mut self, task: u32, at: u64, len: u64) {
        let hit = |a: u64, l: u64| a < at.saturating_add(len) && at < a.saturating_add(l);
        for p in self.pictures.values().filter(|_| task == 0).flat_map(|p| &p.1) { p.leave(&hit); }
        self.kept.retain(|k, s| {
            if k.0 != task { return true; }
            match &s.what { Kept::Buffer(_) => !s.object.buffer().is_some_and(|b| !b.private && hit(b.at, b.len)), Kept::Texture(p, _) => { if !matches!(p.home, Home::Mac { shared: Some(_), .. }) { p.leave(&hit); } true } Kept::Texels(_) => false, _ => true }
        });
    }

    /// An object is gone. In task 0 that is a shared picture.
    pub fn forget(&mut self, task: u32, number: u32) {
        self.kept.remove(&(task, number));
        if let Some(l) = self.lists.get_mut(&task).and_then(|l| l.get_mut(number as usize)) { *l = (0, 0); }
        if task == 0 { if self.pictures.remove(&number).is_some() { self.kept.retain(|_, s| !matches!(&s.what, Kept::Texture(p, _) if matches!(p.home, Home::Mac { shared: Some((n, _)), .. } if n == number))); } }
    }
    pub fn forget_task(&mut self, task: u32) { self.kept.retain(|k, _| k.0 != task); self.lists.remove(&task); self.open.remove(&task); }

    /// Looks for new pipelines, so that they are ready when they are needed. Their shaders are read now: macOS may take them away before the first use.
    pub fn look_ahead(&mut self, mac: &dyn Mac, task: u32) {
        let start = times::start();
        let new = mac.list(task);
        let mut old = self.lists.remove(&task).unwrap_or_default();
        old.resize(new.len(), (0, 0));
        for (n, (now, before)) in new.iter().zip(&mut old).enumerate().filter(|(_, (now, before))| now != before) {
            // One whose memory, or that of its shaders, isn't there yet is looked at again.
            if now.0 as u8 != 7 { *before = *now; continue; }
            let Some(object) = mac.object(task, n as u32) else { continue };
            if !matches!(object.read(), Some(Thing::Render(_) | Thing::Compute(_))) || self.kept.get(&(task, n as u32)).is_some_and(|s| s.object == object) { *before = *now; continue; }
            let Ok(what) = self.pipeline(mac, task, &object) else { continue };
            *before = *now;
            self.kept.insert((task, n as u32), Slot { object, what, copied: false, turn: 0 });
        }
        self.lists.insert(task, old);
        times::end(Stage::Ahead, start);
    }

    fn pipeline(&mut self, mac: &dyn Mac, task: u32, object: &Object) -> Result<Kept> {
        let thing = object.read();
        let Some(Thing::Render(about) | Thing::Compute(about)) = &thing else { fail!("a pipeline that can't be read") };
        let Some(f) = crate::state::Fields::new(about) else { fail!("a pipeline without fields") };
        let shader = |n: Option<u32>| -> Result<Library> {
            let found = n.and_then(|n| mac.object(task, n)).and_then(|o| if let Some(Thing::Shader(at, len)) = o.read() { Some((at, len)) } else { None });
            let Some(code) = found.filter(|f| f.1 <= 64 << 20).and_then(|(at, len)| mac.read(task, at, len)) else { fail!("a pipeline whose shader {n:x?} can't be read: {found:x?}") };
            Ok(code)
        };
        let (v, folder) = (&self.vulkan, self.folder.clone());
        Ok(if matches!(thing, Some(Thing::Render(_))) {
            let p = Arc::new(pipeline::Render::new(v, folder, about.clone(), shader(f.get(1))?, f.get(2).map(|n| shader(Some(n))).transpose()?));
            let _ = self.jobs.send(Job::Render(p.clone()));
            Kept::Render(p)
        } else {
            let p = Arc::new(pipeline::Compute::new(v, folder, shader(f.get(0))?));
            let _ = self.jobs.send(Job::Compute(p.clone()));
            Kept::Compute(p)
        })
    }

    /// What macOS asks about a compute pipeline: most threads in a group, threads that run together, bytes of group memory that the shader has itself.
    pub fn about_pipeline(&mut self, mac: &dyn Mac, task: u32, number: u32) -> [u32; 3] {
        // A shader can take long.
        self.send();
        self.look_ahead(mac, task);
        let most = self.vulkan.limits.max_compute_work_group_invocations.min(1024);
        let own = match self.kept.get(&(task, number)).map(|s| &s.what) { Some(Kept::Compute(p)) => match p.parts() { Ok(p) => p.main.shader.group_memory, Err(e) => { let e = e.clone(); self.say(e); 0 } }, _ => 0 };
        [most, self.vulkan.threads_together, own]
    }
}
impl Drop for Renderer { fn drop(&mut self) { unsafe { let _ = self.vulkan.dev.device_wait_idle(); } } }

impl Pic {
    fn new(image: Image, home: Home) -> Pic { Pic { old: AtomicBool::new(!matches!(home, Home::None)), image, home, drawn: Default::default(), made: Default::default(), turn: Default::default() } }
    /// The number and plane of a shared picture.
    fn shared(&self) -> Option<(u32, u32)> { if let Home::Mac { shared, .. } = self.home { shared } else { None } }
    fn leave(&self, hit: &impl Fn(u64, u64) -> bool) { if let Home::Mac { layout, window, .. } = &self.home { if hit(layout.at, layout.len) { *window.lock().unwrap() = None; } } }
    /// Whether its content can be brought to and from the Mac's memory: several samples and depth with stencil lie there in a way that isn't known, and macOS keeps them on the GPU.
    fn plain(&self) -> bool { self.image.about.samples == 1 && self.image.format.seen() != vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL }
}

/// One work on its way into a list of commands.
pub struct Go<'a> {
    pub v: Arc<Vulkan>, pub r: &'a mut Renderer, pub mac: &'a dyn Mac, pub f: Frame, pub task: u32,
    /// Between the start and end of drawing. `unsettled`: something was written that the next command may read.
    pub drawing: bool, pub unsettled: bool,
    /// The running count of visible pixels, and those that are done: query, where in the buffer.
    pub query: Option<(u32, u64)>, pub asked: Vec<(u32, u64)>,
    /// Textures in buffers that were written.
    back: Vec<Arc<Pic>>,
    late: Vec<Late>,
}

impl Go<'_> {
    fn piece(&mut self, p: &Piece) {
        self.r.turn += 1;
        let mut open = self.r.open.remove(&self.task).filter(|o| p.continues && o.pass == p.pass).unwrap_or_else(|| crate::draw::Open::new(p.pass));
        open.again();
        for &(what, c) in &p.commands {
            match name(what) {
                Some((_, least)) if c.len() >= least => {}
                Some((n, _)) => { self.r.say(format!("{n}: too short")); continue }
                None => { self.r.say(format!("unknown command {what:#x} in drawing work")); continue }
            }
            let done = match p.pass { Pass::Copy => { self.r.turn += 1; let r = self.copy(what, c); self.give_back(); r } Pass::Render => self.render(&mut open, what, c), Pass::Compute => self.compute(&mut open, what, c) };
            if let Err(e) = done { self.r.say(format!("{}: {e}", name(what).unwrap().0)); }
        }
        if p.pass == Pass::Render && !p.more { if let Err(e) = self.finish(&mut open) { self.r.say(format!("a pass: {e}")); } }
        self.outside();
        self.answers(&open);
        self.give_back();
        if p.more { self.r.open.insert(self.task, open); }
    }

    /// Between passes: also ends the one that is running.
    pub fn outside(&mut self) {
        if !self.drawing { return; }
        unsafe { if let Some((n, at)) = self.query.take() { self.v.dev.cmd_end_query(self.f.cmd, self.f.queries, n); self.asked.push((n, at)); } self.v.dev.cmd_end_rendering(self.f.cmd); }
        self.drawing = false;
    }
    /// Everything before this is done, and seen by what follows. shortcut: always everything for everything, name the textures and buffers if the GPU waits too much.
    pub fn settle(&mut self) {
        if !std::mem::replace(&mut self.unsettled, true) { return; }
        let all = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).src_access_mask(vk::AccessFlags2::MEMORY_WRITE).dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        unsafe { self.v.dev.cmd_pipeline_barrier2(self.f.cmd, &vk::DependencyInfo::default().memory_barriers(&all)); }
    }

    /// The object as it is now.
    pub fn kept(&mut self, task: u32, number: u32) -> Result<Kept> {
        let turn = self.r.turn;
        if let Some(s) = self.r.kept.get(&(task, number)).filter(|s| s.turn == turn) { return Ok(s.what.clone()); }
        let (start, found) = (times::start(), self.mac.object(task, number));
        times::end(Stage::Objects, start);
        let Some(object) = found else { fail!("object {number} of task {task} isn't there") };
        if let Some(s) = self.r.kept.get_mut(&(task, number)).filter(|s| s.object == object) { s.turn = turn; return Ok(s.what.clone()); }
        let (what, copied) = self.make(task, &object)?;
        self.r.kept.insert((task, number), Slot { object, what: what.clone(), copied, turn });
        Ok(what)
    }

    fn make(&mut self, task: u32, object: &Object) -> Result<(Kept, bool)> {
        let v = self.v.clone();
        let Some(thing) = object.read() else { fail!("an object of kind {} that can't be read", object.kind) };
        Ok((match thing {
            Thing::Buffer(b) => {
                if b.len == 0 || b.len > 4 << 30 { fail!("a buffer of {} bytes", b.len) }
                if b.private {
                    let new = Arc::new(Buffer::new(&v, b.len, Where::Gpu)?);
                    // Never what another program left there.
                    self.outside(); self.settle();
                    unsafe { v.dev.cmd_fill_buffer(self.f.cmd, new.raw, 0, vk::WHOLE_SIZE, 0); }
                    self.f.hold(&new);
                    return Ok((Kept::Buffer(new), false));
                }
                if let Some(w) = self.mac.window(task, b.at, b.len).filter(|w| w.writable) { return Ok((Kept::Buffer(Arc::new(Buffer::on(&v, w)?)), false)); }
                // shortcut: the Mac's program may write to it without a word, which this copy doesn't notice. So far it was always a file or other constant data.
                let Some(bytes) = self.mac.read(task, b.at, b.len) else { fail!("a buffer that isn't in the Mac's memory") };
                let new = Buffer::new(&v, b.len, Where::Both)?;
                new.write(0, &bytes);
                return Ok((Kept::Buffer(Arc::new(new)), true));
            }
            Thing::Texture(t, layout) => { let home = if t.private { Home::None } else { Home::Mac { task, layout, shared: None, window: Mutex::new(None) } }; Kept::Texture(Arc::new(Pic::new(Image::new(&v, &t, false)?, home)), t.format) }
            Thing::Shared(t, picture, plane) => Kept::Texture(self.picture(picture, plane, &t)?, t.format),
            Thing::OnBuffer(t, buffer, offset, line) => {
                let Some(f) = crate::formats::format(t.format) else { fail!("a texture of Metal's format {}", t.format) };
                if t.kind == 9 {
                    let b = self.buffer(task, buffer)?;
                    let range = t.size[0] as u64 * f.bytes as u64;
                    if !b.holds(offset, range) || offset % v.limits.min_texel_buffer_offset_alignment != 0 || t.size[0] > v.limits.max_texel_buffer_elements { fail!("a texture outside of its buffer") }
                    let raw = unsafe { v.dev.create_buffer_view(&vk::BufferViewCreateInfo::default().buffer(b.raw).format(f.vk).offset(offset).range(range), None) }.map_err(|e| v.wrong("a buffer as a texture", e))?;
                    return Ok((Kept::Texels(Arc::new(Texels { vulkan: v, buffer: b, raw })), false));
                }
                let layout = Layout { at: 0, len: 0, offset, slice: 0, levels: vec![Level { offset: 0, line, size: t.size }] };
                Kept::Texture(Arc::new(Pic::new(Image::new(&v, &t, false)?, Home::Buffer { task, buffer, layout })), t.format)
            }
            Thing::View(w) => Kept::View(w),
            Thing::Sampler(s) => Kept::Sampler(s),
            Thing::Depth(d) => Kept::Depth(d),
            Thing::Render(_) | Thing::Compute(_) => self.r.pipeline(self.mac, task, object)?,
            Thing::Shader(..) | Thing::Fence => Kept::Nothing,
        }, false))
    }

    /// A picture that programs share is on the GPU once, or once for each size: a texture can be a corner of its picture.
    fn picture(&mut self, number: u32, plane: u32, t: &Texture) -> Result<Arc<Pic>> {
        let shared = Some((number, plane));
        let Some(object) = self.mac.object(0, number) else { fail!("a shared picture that isn't there") };
        let Some(f) = crate::formats::format(t.format) else { fail!("a shared picture of Metal's format {}", t.format) };
        if let Some(p) = self.r.pictures.get(&number).filter(|p| p.0 == object).and_then(|p| p.1.iter().find(|p| p.image.about.size == t.size && p.image.format.bytes == f.bytes && p.shared() == shared)) { return Ok(p.clone()); }
        let Some(p) = object.picture(plane) else { fail!("a shared picture that can't be read") };
        // A texel can be several pixels: CoreImage writes 4 at once.
        if t.size[0] as u64 * f.bytes as u64 > p.line || t.size[1] > p.size[1] || t.size[2] != 1 { fail!("a shared picture of {:?}, {} bytes per line, used as {t:?}", p.size, p.line) }
        let layout = Layout { at: p.at, len: p.len, offset: p.offset, slice: 0, levels: vec![Level { offset: 0, line: p.line, size: t.size }] };
        let new = Arc::new(Pic::new(Image::new(&self.v, t, true)?, Home::Mac { task: 0, layout, shared, window: Mutex::new(None) }));
        let all = self.r.pictures.entry(number).or_insert_with(|| (object.clone(), vec![]));
        if all.0 != object { *all = (object, vec![]); }
        // Sizes that nothing uses any more.
        all.1.retain(|p| p.drawn.load(Relaxed) || Arc::strong_count(p) > 1);
        all.1.push(new.clone());
        Ok(new)
    }

    pub fn buffer(&mut self, task: u32, number: u32) -> Result<Arc<Buffer>> {
        let Kept::Buffer(b) = self.kept(task, number)? else { fail!("something else instead of a buffer") };
        self.f.hold(&b);
        Ok(b)
    }

    /// The content of a buffer with a copy on the GPU: from the Mac's memory, or `back` into it. Other objects are left alone.
    /// shortcut: always the whole buffer, because macOS doesn't say which part; what only the GPU wrote before is lost then.
    fn renew(&mut self, number: u32, back: bool) -> Result<()> {
        let Some(at) = self.mac.object(self.task, number).and_then(|o| o.buffer()).filter(|b| b.private) else { return Ok(()) };
        let own = self.buffer(self.task, number)?;
        let start = times::start();
        let all = |src_offset| [vk::BufferCopy { src_offset, dst_offset: 0, size: own.len }];
        if back {
            let Some(parts) = self.mac.parts(self.task, at.at, at.len) else { fail!("a buffer that the GPU may not bring back") };
            let home = Arc::new(Buffer::new(&self.v, own.len.min(at.len), Where::Pc)?);
            self.late.push(Late { value: 0, from: home.clone(), rows: vec![(0, home.len)], parts });
            self.f.hold(&home);
            self.settle();
            unsafe { self.v.dev.cmd_copy_buffer(self.f.cmd, own.raw, home.raw, &all(0)); }
        } else {
            let Some(bytes) = self.mac.read(self.task, at.at, at.len) else { fail!("a buffer that isn't in the Mac's memory") };
            let (raw, from) = self.f.put(&bytes)?;
            self.settle();
            unsafe { self.v.dev.cmd_copy_buffer(self.f.cmd, raw, own.raw, &all(from)); }
        }
        times::end(Stage::Copy, start);
        Ok(())
    }

    /// A texture or a view of one, with its content up to date.
    pub fn texture(&mut self, number: u32) -> Result<Seen> {
        let (mut number, mut views) = (number, vec![]);
        let (pic, format) = loop { match self.kept(self.task, number)? { Kept::Texture(p, f) => break (p, f), Kept::View(v) if views.len() < 4 => { number = v.texture; views.push(v); } _ => fail!("something else instead of a texture") } };
        let t = &pic.image.about;
        let mut s = Seen { format, kind: t.kind, levels: (0, t.levels), slices: (0, t.layers), pic: pic.clone() };
        for v in views.iter().rev() {
            let inside = |all: (u32, u32), part: (u32, u32)| (part.1 > 0 && part.0.checked_add(part.1).is_some_and(|end| end <= all.1)).then(|| (all.0 + part.0, part.1));
            let (Some(levels), Some(slices)) = (inside(s.levels, v.levels), inside(s.slices, v.slices)) else { fail!("a view of what isn't there") };
            s = Seen { format: v.format, kind: v.kind, levels, slices, ..s };
        }
        self.f.hold(&pic);
        self.ready(&pic)?;
        Ok(s)
    }

    /// The GPU writes to this texture.
    pub fn writes(&mut self, s: &Seen) {
        s.pic.drawn.store(true, Relaxed);
        for q in self.others(&s.pic) { q.old.store(true, Relaxed); }
        if matches!(s.pic.home, Home::Buffer { .. }) && !self.back.iter().any(|p| Arc::ptr_eq(p, &s.pic)) { self.back.push(s.pic.clone()); }
    }

    /// The same plane of the same shared picture in other sizes.
    fn others(&self, p: &Arc<Pic>) -> Vec<Arc<Pic>> {
        let all = p.shared().and_then(|(n, _)| self.r.pictures.get(&n)).filter(|a| a.1.len() > 1);
        all.map_or(vec![], |a| a.1.iter().filter(|q| !Arc::ptr_eq(p, q) && p.shared() == q.shared()).cloned().collect())
    }

    fn ready(&mut self, p: &Arc<Pic>) -> Result<()> {
        // What was drawn in another size of this picture comes over through the Mac's memory.
        for q in self.others(p) {
            if q.drawn.load(Relaxed) && !q.old.load(Relaxed) { self.f.hold(&q); self.bring(&q, true)?; q.drawn.store(false, Relaxed); p.old.store(true, Relaxed); }
        }
        let on_buffer = matches!(p.home, Home::Buffer { .. });
        let old = p.plain() && if on_buffer { p.turn.swap(self.r.turn, Relaxed) != self.r.turn } else { p.old.load(Relaxed) };
        if !p.made.swap(true, Relaxed) {
            self.outside(); self.settle();
            let new = [vk::ImageMemoryBarrier2::default().dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE).new_layout(GENERAL).image(p.image.raw).subresource_range(p.image.whole())];
            unsafe { self.v.dev.cmd_pipeline_barrier2(self.f.cmd, &vk::DependencyInfo::default().image_memory_barriers(&new)); }
            if !old { self.empty(&p.image)?; }
        }
        if !old { return Ok(()); }
        p.old.store(false, Relaxed);
        self.bring(p, false)
    }

    /// Zeros instead of what another program left there.
    fn empty(&mut self, i: &Image) -> Result<()> { unsafe {
        let (d, cmd) = (self.v.clone(), self.f.cmd);
        if i.format.compressed() {
            let [w, h, z] = i.size(0);
            let zeros = Arc::new(Buffer::new(&self.v, w.div_ceil(4) as u64 * h.div_ceil(4) as u64 * z as u64 * i.format.bytes as u64, Where::Gpu)?);
            self.f.hold(&zeros);
            d.dev.cmd_fill_buffer(cmd, zeros.raw, 0, vk::WHOLE_SIZE, 0);
            self.unsettled = true; self.settle();
            let all: Vec<_> = (0..i.about.levels).map(|l| { let [width, height, depth] = i.size(l); vk::BufferImageCopy::default().image_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: l, base_array_layer: 0, layer_count: 1 }).image_extent(vk::Extent3D { width, height, depth }) }).collect();
            for slice in 0..i.about.layers { let all: Vec<_> = all.iter().map(|c| { let mut c = *c; c.image_subresource.base_array_layer = slice; c }).collect(); d.dev.cmd_copy_buffer_to_image(cmd, zeros.raw, i.raw, GENERAL, &all); }
        } else if i.format.aspect() == vk::ImageAspectFlags::COLOR { d.dev.cmd_clear_color_image(cmd, i.raw, GENERAL, &Default::default(), &[i.whole()]); }
        else { d.dev.cmd_clear_depth_stencil_image(cmd, i.raw, GENERAL, &Default::default(), &[i.whole()]); }
        Ok(())
    } }

    /// Brings a texture's content from the Mac's memory to the GPU, or `back`.
    fn bring(&mut self, p: &Arc<Pic>, back: bool) -> Result<()> {
        if !p.plain() { return Ok(()); }
        let mut late = None;
        let (raw, start, len, layout) = match &p.home {
            Home::None => return Ok(()),
            Home::Buffer { task, buffer, layout } => { let b = self.buffer(*task, *buffer)?; (b.raw, 0, b.len, layout) }
            Home::Mac { task, layout, window, .. } => {
                let mut w = window.lock().unwrap();
                let parts = if w.is_none() { self.mac.parts(*task, layout.at, layout.len) } else { None };
                if parts.as_ref().is_some_and(|p| p.len() <= PARTS) { if let Some(new) = self.mac.window(*task, layout.at, layout.len).filter(|w| w.writable) { *w = Some(Arc::new(Buffer::on(&self.v, new)?)); } }
                match (&*w, parts) {
                    (Some(b), _) => { self.f.hold(b); (b.raw, 0, b.len, layout) }
                    (None, None) if back => fail!("a texture that the GPU may not bring back"),
                    (None, parts) => {
                        // What is still on its way back is newer than the Mac's memory.
                        let newer = parts.as_ref().and_then(|p| self.late.iter().rev().find(|l| l.parts == *p).map(|l| (l.from.clone(), true)).or_else(|| self.r.late.lock().unwrap().iter().rev().find(|l| l.parts == *p).map(|l| (l.from.clone(), false))));
                        let raw = match (newer, back) {
                            (Some((b, own)), _) if own || !back => { self.f.hold(&b); if back { late = Some((b.clone(), parts.unwrap())); } b.raw }
                            (newer, true) => {
                                // With what is beside the texture, for others in the same memory.
                                let mut new = Buffer::new(&self.v, layout.len, Where::Pc)?;
                                if newer.is_none() && !self.mac.copy(*task, layout.at, new.bytes_mut()) { fail!("a texture that isn't in the Mac's memory") }
                                let new = Arc::new(new);
                                self.f.hold(&new);
                                if let Some((b, _)) = newer {
                                    self.f.hold(&b);
                                    self.outside(); self.settle();
                                    unsafe { self.v.dev.cmd_copy_buffer(self.f.cmd, b.raw, new.raw, &[vk::BufferCopy { src_offset: 0, dst_offset: 0, size: layout.len }]); }
                                }
                                late = Some((new.clone(), parts.unwrap()));
                                new.raw
                            }
                            _ => { let mac = self.mac; self.f.large(layout.len, |to| mac.copy(*task, layout.at, to))? }
                        };
                        (raw, 0, layout.len, layout)
                    }
                }
            }
        };
        let i = &p.image;
        let mut all = vec![];
        for (n, l) in layout.levels.iter().enumerate() {
            let size = i.size(n as u32);
            if l.size != size { fail!("a texture whose level {n} has {:?} instead of {size:?}", l.size) }
            for slice in 0..i.about.layers {
                let Some(at) = (slice as u64).checked_mul(layout.slice).and_then(|s| s.checked_add(layout.offset)?.checked_add(l.offset)) else { fail!("a texture outside of its memory") };
                let mut r = region(&i.format, i.format.seen(), len, at, l.line, 0, n as u32, slice, [0; 3], size, size)?;
                r.buffer_offset += start;
                all.push(r);
            }
        }
        if let Some((from, parts)) = late {
            let (f, mut rows) = (&i.format, vec![]);
            for r in &all {
                let (line, lines) = (r.buffer_row_length as u64 / f.block[0] as u64 * f.bytes as u64, r.buffer_image_height as u64 / f.block[1] as u64);
                let (wide, high) = (r.image_extent.width.div_ceil(f.block[0]) as u64 * f.bytes as u64, r.image_extent.height.div_ceil(f.block[1]) as u64);
                for z in 0..r.image_extent.depth as u64 { rows.extend((0..high).map(|y| (r.buffer_offset + (z * lines + y) * line, wide))); }
            }
            rows.sort_unstable();
            self.late.push(Late { value: 0, from, rows, parts });
        }
        self.outside(); self.settle();
        unsafe { if back { self.v.dev.cmd_copy_image_to_buffer(self.f.cmd, i.raw, GENERAL, raw, &all); } else { self.v.dev.cmd_copy_buffer_to_image(self.f.cmd, raw, i.raw, GENERAL, &all); } }
        Ok(())
    }

    fn screen(&mut self, number: u32, to: Window) -> Result<Changed> {
        let Some(p) = self.mac.object(0, number).and_then(|o| o.picture(0)) else { fail!("picture {number} isn't there") };
        // Most often it is known from drawing, with its real format.
        let p = self.picture(number, 0, &Texture { kind: 2, format: 80, usage: 1, size: [p.size[0], p.size[1], 1], levels: 1, samples: 1, layers: 1, private: false })?;
        if !matches!(p.image.format.vk, vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB) { fail!("a picture of format {:?}", p.image.format.vk) }
        self.f.hold(&p);
        self.ready(&p)?;
        let s = match &self.r.screen { Some(s) if s.lock().unwrap().is_for(&to) => s.clone(), _ => { let s = Arc::new(Mutex::new(Screen::new(&self.v, to)?)); self.r.screen = Some(s.clone()); s } };
        self.f.hold(&s);
        let size = p.image.size(0);
        // As R32Uint: a pixel's 4 bytes as they are.
        let view = p.image.look(Look { kind: vk::ImageViewType::TYPE_2D, format: 53, aspect: vk::ImageAspectFlags::empty(), levels: (0, 1), slices: (0, 1), usage: vk::ImageUsageFlags::SAMPLED })?;
        let mut s = s.lock().unwrap();
        let set = self.f.set(s.layout())?;
        self.outside(); self.settle();
        s.show(self.f.cmd, (set, view, [size[0], size[1]]))
    }

    /// Textures in buffers go back into them.
    fn give_back(&mut self) { for p in std::mem::take(&mut self.back) { if let Err(e) = self.bring(&p, true) { self.r.say(e); } } }

    pub fn zeros(&self) -> Arc<Buffer> { self.r.zeros.clone() }
    pub fn sampler(&mut self, s: &Sampling) -> Result<vk::Sampler> {
        if !self.r.samplers.contains_key(s) { if self.r.samplers.len() >= 2000 { self.r.samplers.clear(); } let new = Arc::new(pipeline::Sampler::new(&self.v, s)?); self.r.samplers.insert(*s, new); }
        let s = self.r.samplers[s].clone();
        self.f.hold(&s);
        Ok(s.raw)
    }
}
impl Texels { pub fn keep(&self, f: &mut Frame) { f.hold(&self.buffer); } }
