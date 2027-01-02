//! The graphics device that macOS's own driver for virtual Macs expects. It reads that driver's commands, and `rwsm_gpu` does the work on the PC's GPU. The one display's pictures go to the service through `screen.rs`.
//! Three threads: one takes the commands in the order they come, so that a processor of the Mac never waits for them, one tells macOS what is finished, and one beats for the display, as often as it has pictures a second.
use crate::bus::{get, put, Device};
use crate::hv::Machine;
use crate::mem::Ram;
use crate::pci::{About, Bar, Function, MSI};
use crate::screen::Screen;
use crate::task::Task;
use rwsm_gpu::pipeline::MAKING;
use rwsm_gpu::render::{Mac, Renderer, Ticket};
use rwsm_gpu::screen::Changed;
use rwsm_gpu::state::{long, words, Object};
use rwsm_gpu::times::{self, Stage};
use rwsm_gpu::vulkan::{Vulkan, Window};
use rwsm_gpu::work::{name, Piece, Work};
use rwsm_runtime::{graphics, vm::frames::Size};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const SIZE: u32 = 0x10000;

// Registers, found by watching the driver. Page numbers count pages of 4 KB.
const ON: u64 = 0x1000;
const LENGTH: u64 = 0x1004;
const WRITTEN: u64 = 0x1008;
const READ: u64 = 0x100c;
/// Where the commands start in the queue's memory.
const START: u64 = 0x1010;
/// Why there was an interrupt, a bit for each channel or display. Reading clears them.
const DISPLAYS: u64 = 0x1014;
const DONE: u64 = 0x1018;
const FAULTS: u64 = 0x102c;
/// A page with the other channels, from CHANNELS on.
const SHARED: u64 = 0x101c;
const CHANNELS: u64 = 0x400;
/// The driver has put commands into this channel.
const KICK: u64 = 0x1020;
/// The driver waited too long for this channel: it has cancelled what isn't finished, and the channel is to be read again.
const AGAIN: u64 = 0x1028;
/// The queue's memory. It starts with the number of the last finished command of each channel.
const QUEUE: u64 = 0x1030;
// 0x1034: the driver writes the version it speaks, 6, and reads the one to use, so it keeps what was written.
/// How many displays there can be.
const PORTS: u64 = 0x122c;

// Commands.
/// One that the driver has cancelled, on any channel: it only counts as finished.
const CANCELLED: u32 = 0x1e;
const END_TASK: u32 = 0x20;
const UNMAPPED: u32 = 0x22;
const END_OBJECT: u32 = 0x25;
const END_STATE: u32 = 0x28;
/// Where a task's objects are. Comes again when they need more room.
const HEAP: u32 = 0x33;
/// The Mac has written to shared pictures, or wants to see what the GPU drew.
const CHANGED: u32 = 0x34;
const SHOW: u32 = 0x35;
const END_PICTURE: u32 = 0x36;
const WORK: u32 = 0x37;
const NEW_TASK: u32 = 0x38;
const MAPPED: u32 = 0x39;
const DEVICE_INFO: u32 = 0x3a;
/// What a compute pipeline needs, asked once for each.
const PIPELINE_INFO: u32 = 0x3b;
const BACK: u32 = 0x3c;

/// The first display's channel. It has numbers of its own for the commands.
const DISPLAY: u32 = 5;
/// Where the display's page is. macOS waits for the answer, which is in that page.
const PLUG: u32 = 1;
const PICTURE: u32 = 6;
/// The same with a gamma table.
const PICTURE_GAMMA: u32 = 7;

// The display's page: what has happened, a bit each, and what macOS wants to be told.
const EVENTS: u64 = 0x100;
const WANTED: u64 = 0x104;
const BEAT: u32 = 1;
const ONLINE: u32 = 4;

/// The answer to "device info": a field's number, then its value; 0 ends the list. All fields are in docs/rust-vm-engine-gpu.md.
/// macOS uses whatever it is told about, so these are only what WindowServer needs and the limits that go with it, no extras.
fn info(v: &Vulkan) -> [(u32, u32); 11] {
    let l = &v.limits;
    let side = l.max_compute_work_group_size.map(|n| n.min(1024));
    let samples = (l.framebuffer_color_sample_counts & l.framebuffer_depth_sample_counts & l.framebuffer_stencil_sample_counts).as_raw();
    let (threads, memory) = (l.max_compute_work_group_invocations.min(1024), l.max_compute_shared_memory_size.min(32768));
    [
        (1, if samples & 4 != 0 { 4 } else { 1 }),   // most samples per pixel
        (3, side[0]), (4, side[1]), (5, side[2]), (6, memory),   // a thread group's width, height and depth, and its memory
        (13, 256),   // alignment of a line of a texture in a buffer
        (18, 0x20002),   // shader version 2.2: the lowest that macOS 26 takes here
        (29, threads), (31, memory),   // threads in a group, and its memory again
        (35, l.max_image_array_layers.min(2048)),   // layers of a texture
        (40, 256),   // least alignment of a line
    ]
}

/// With RWSM_GPU_DUMP the log also gets each access to a register, each command, the content of the drawing work, and each object that is new or has changed since the task's last work. For development: this is what is on the Mac's screen.
type Dump = Option<HashMap<(u32, u32), (u32, Object)>>;

/// Which command it is, for the log. Most start with their task's number.
#[derive(Clone, Copy)]
struct Which { channel: u32, number: u32, what: u32, first: u32 }
impl std::fmt::Display for Which { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "command {} of channel {} ({:#x}, task {})", self.number, self.channel, self.what, self.first) } }

/// A finished command. The ticket: what the GPU has to do first. The size: that was a picture for the screen. The time: when it was given to the GPU, only while times are taken.
type Finished = (Which, Option<Ticket>, Option<(Size, Changed)>, Option<Instant>);

/// What a thread is busy with, since when, and whether the log says so already.
type Busy = Option<(Which, Instant, bool)>;
/// Longer than this for one command is worth a line in the log.
const LONG: Duration = Duration::from_secs(1);

/// How far a channel is read, since when nothing changes although there is more, and whether the log says so already.
type Seen = (u32, Option<Instant>, bool);

pub struct Gpu { dump: bool, last: Mutex<(bool, u64, u64, u32)>, registers: Mutex<Vec<u8>>, machine: Weak<Machine>, function: OnceLock<Weak<Function>>, kicks: Mutex<Sender<(u32, Option<Instant>)>>, /// Kicks that aren't done.
    kicked: AtomicU32, /// The command that is being taken, and the one whose end is waited for.
    busy: [Mutex<Busy>; 2], /// Commands of each channel that wait for the GPU.
    waiting: Mutex<[u32; 32]>, screen: Arc<Screen>, /// Where the display's page is. 0: macOS has none yet.
    display: AtomicU64, /// The sizes that macOS can choose from: the plain screen's, and on a graphics card the large desktop's for app windows.
    sizes: Vec<(u16, u16)> }

/// The PC's GPU, ready to draw. `which`: a part of its name; if it fits none, the best is taken. `shaders`: the folder for translated shaders.
/// The error starts as one of the texts in graphics.rs, which the service looks for in the log.
pub fn renderer(which: &str, shaders: PathBuf) -> Result<Renderer, String> {
    let (all, why) = Vulkan::all();
    for w in &why { crate::note!("gpu: {w}"); }
    let Some(vulkan) = all.iter().find(|v| v.name.contains(which)).or(all.first()).cloned() else {
        return Err(if why.iter().any(|w| w.starts_with("no Vulkan")) { graphics::OWN_NO_VULKAN } else { graphics::OWN_TOO_OLD }.into());
    };
    crate::note!("gpu: draws on {}", vulkan.name);
    Renderer::new(vulkan, Some(shaders), Box::new(|t| crate::note!("gpu: {t}"))).map_err(|e| { crate::note!("gpu: {e}"); graphics::OWN_TOO_OLD.into() })
}

impl Gpu {
    /// The numbers are those of Apple's public ParavirtualizedGraphics interface: PG_PCI_VENDOR_ID, PG_PCI_DEVICE_ID, PG_PCI_BAR_MMIO and PG_PCI_MAX_MSI_VECTORS.
    /// `trial`: this run's folder, if it is only a trial. RWSM_GPU_DUMP writes the shaders there.
    pub fn function(machine: &Arc<Machine>, screen: &Arc<Screen>, renderer: Renderer, trial: Option<PathBuf>) -> Result<Arc<Function>, String> {
        let about = About { vendor: 0x106b, device: 0xeeee, subsystem: (0x106b, 0xeeee), class: 0x038000, revision: 0 };
        let mut registers = vec![0; SIZE as usize];
        put(&mut registers, PORTS, 4, 1);
        let (kicks, take) = channel();
        let sizes = std::iter::once(screen.size).chain(screen.desktop.filter(|_| renderer.vulkan.card)).collect();
        let gpu = Arc::new(Gpu { dump: std::env::var_os("RWSM_GPU_DUMP").is_some(), last: Mutex::new((false, 0, 0, 0)), registers: Mutex::new(registers), machine: Arc::downgrade(machine), function: OnceLock::new(), kicks: Mutex::new(kicks), kicked: AtomicU32::new(0), busy: Default::default(), waiting: Mutex::new([0; 32]), screen: screen.clone(), display: AtomicU64::new(0), sizes });
        let f = Function::new(machine, about, [Some(Bar::Mem(SIZE)), None, None, None, None, None], Some(gpu.clone()), None, &[MSI.to_vec()]);
        let _ = gpu.function.set(Arc::downgrade(&f));
        let (finished, wait) = channel::<Finished>();
        let worker = Worker { gpu: Arc::downgrade(&gpu), renderer, tasks: HashMap::new(), strange: HashSet::new(), dump: gpu.dump.then(HashMap::new), finished, taken: [0; 32], busy: 0, shows: None, trial };
        // They end with the device: then nobody sends anything more.
        std::thread::Builder::new().name("gpu".into()).spawn(move || worker.run(take)).map_err(|e| e.to_string())?;
        let (beat, pause) = (Arc::downgrade(&gpu), Duration::from_secs(1) / screen.rate);
        std::thread::Builder::new().name("gpu display".into()).spawn(move || {
            let (mut next, mut seen, mut told) = (Instant::now(), [(0, None, false); 32], Instant::now());
            loop {
                next += pause;
                match next.checked_duration_since(Instant::now()) { Some(time) => std::thread::sleep(time), None => next = Instant::now() }   // the PC slept
                let Some(g) = beat.upgrade() else { return };
                g.beat();
                g.look(&mut seen);
                if times::on() && told.elapsed() > Duration::from_secs(2) { told = Instant::now(); crate::stats::times(); }
            }
        }).map_err(|e| e.to_string())?;
        let gpu = Arc::downgrade(&gpu);
        std::thread::Builder::new().name("gpu finished".into()).spawn(move || { let mut shown = None; for (which, ticket, picture, since) in wait {
            if let Some(t) = ticket {
                if let Some(g) = gpu.upgrade() { g.now(1, Some(which)); }
                // The machine is there as long as something in it isn't finished.
                let m = gpu.upgrade().and_then(|g| g.machine.upgrade());
                t.wait(&|at, b| if let Some(m) = &m { m.ram.write(at, b); });
            }
            let Some(g) = gpu.upgrade() else { return };
            g.now(1, None);
            if let Some((size, changed)) = picture { g.screen.shown(size, changed.bits()); times::end(Stage::Screen, since); times::end(Stage::Gap, shown); shown = times::start(); }
            g.finish(which.channel, which.number);
            times::end(Stage::Done, since);
            g.waiting.lock().unwrap()[which.channel as usize] -= 1;
        } }).map_err(|e| e.to_string())?;
        Ok(f)
    }

    /// One line per access; the same again and again gives one line with their number.
    fn log(&self, write: bool, offset: u64, size: u8, value: u64) {
        if !self.dump { return; }
        let mut l = self.last.lock().unwrap();
        if (l.0, l.1, l.2) == (write, offset, value) { l.3 += 1; if l.3.is_power_of_two() { crate::note!("gpu:   again, {} times", l.3); } return; }
        *l = (write, offset, value, 0);
        crate::note!("gpu: {} {offset:#06x} ({size}) {} {value:#x}", if write { "write" } else { "read " }, if write { "<-" } else { "->" });
    }

    /// Notes what a thread is busy with: 0 takes commands, 1 waits for the GPU.
    fn now(&self, thread: usize, which: Option<Which>) {
        let before = std::mem::replace(&mut *self.busy[thread].lock().unwrap(), which.map(|w| (w, Instant::now(), false)));
        if let Some((w, since, true)) = before { crate::note!("gpu: {w} took {:.2} s", since.elapsed().as_secs_f64()); }
    }

    /// Looks for commands that don't get done, for the log.
    fn look(&self, seen: &mut [Seen; 32]) {
        let Some(m) = self.machine.upgrade() else { return };
        if m.stop.paused() { *seen = [(0, None, false); 32]; return; }
        for (thread, busy) in self.busy.iter().enumerate() {
            let Some((which, since, told @ false)) = &mut *busy.lock().unwrap() else { continue };
            if since.elapsed() < LONG { continue; }
            *told = true;
            crate::note!("gpu: {which} isn't done after {} s: {}", LONG.as_secs(), if thread == 1 { "the PC's GPU is still busy" } else if MAKING.load(SeqCst) != 0 { "a shader is being made" } else { "it is still being taken, or waits for a lock" });
        }
        let r = self.registers.lock().unwrap();
        let (on, shared) = (get(&r, ON, 4) & 1 != 0, get(&r, SHARED, 4) << 12);
        drop(r);
        if !on || shared == 0 { return; }
        for (channel, s) in seen.iter_mut().enumerate().skip(1) {
            let entry = shared + CHANNELS + channel as u64 * 20 - 20;
            let (written, read) = (m.ram.u32(entry), m.ram.u32(entry + 4));
            if read != written && read == s.0 && self.kicked.load(SeqCst) == 0 {
                let since = *s.1.get_or_insert_with(Instant::now);
                if !s.2 && since.elapsed() > Duration::from_millis(100) { s.2 = true; crate::note!("gpu: channel {channel} has unread commands, {} bytes, that macOS didn't announce", written.wrapping_sub(read)); }
            } else {
                if let (_, Some(since), true) = s { crate::note!("gpu: channel {channel} goes on after {:.2} s", since.elapsed().as_secs_f64()); }
                *s = (read, None, false);
            }
        }
    }

    /// Tells macOS that a command is done.
    fn finish(&self, channel: u32, number: u32) {
        let Some(m) = self.machine.upgrade() else { return };
        let r = self.registers.lock().unwrap();
        m.ram.write((get(&r, QUEUE, 4) << 12) + channel as u64 * 4, &number.to_le_bytes());
        drop(r);
        self.interrupt(DONE, 1 << channel);
    }
    fn interrupt(&self, register: u64, bit: u64) {
        let mut r = self.registers.lock().unwrap();
        let why = get(&r, register, 4) | bit;
        put(&mut r, register, 4, why);
        drop(r);
        if let Some(f) = self.function.get().and_then(Weak::upgrade) { f.message(); }
    }

    /// Something has happened to the display. macOS takes its events out of the page while this adds one.
    fn event(&self, ram: &Ram, event: u32) {
        let Some(at) = ram.at(self.display.load(SeqCst) + EVENTS, 4) else { return };
        unsafe { AtomicU32::from_ptr(at.cast()) }.fetch_or(event, SeqCst);
        self.interrupt(DISPLAYS, 1);
    }
    /// The display starts its next picture. macOS switches this off when nothing moves.
    fn beat(&self) {
        let Some(m) = self.machine.upgrade() else { return };
        let page = self.display.load(SeqCst);
        if page != 0 && !m.stop.paused() && m.ram.u32(page + WANTED) & BEAT != 0 { self.event(&m.ram, BEAT); }
    }
}

/// The Mac's side for the renderer.
struct Side<'a> { ram: &'a Ram, tasks: &'a HashMap<u32, Task> }
impl Mac for Side<'_> {
    fn list(&self, task: u32) -> Vec<(u32, u64)> { self.tasks.get(&task).map_or(vec![], |t| t.list(self.ram)) }
    fn object(&self, task: u32, number: u32) -> Option<Object> { self.tasks.get(&task)?.object(self.ram, number) }
    fn read(&self, task: u32, at: u64, len: u64) -> Option<Vec<u8>> { self.tasks.get(&task)?.read(self.ram, at, len) }
    fn copy(&self, task: u32, at: u64, to: &mut [u8]) -> bool { self.tasks.get(&task).is_some_and(|t| t.copy(self.ram, at, to)) }
    fn parts(&self, task: u32, at: u64, len: u64) -> Option<Vec<(u64, u64)>> { self.tasks.get(&task)?.parts(self.ram, at, len, true) }
    fn window(&self, task: u32, at: u64, len: u64) -> Option<Window> {
        let t = self.tasks.get(&task)?;
        let (parts, writable) = match t.parts(self.ram, at, len, true) { Some(p) => (p, true), None => (t.parts(self.ram, at, len, false)?, false) };
        let w = self.ram.window(&parts)?;
        Some(Window { at: w.base, len: w.len, writable, keep: Box::new(w) })
    }
}

struct Worker { gpu: Weak<Gpu>, renderer: Renderer, tasks: HashMap<u32, Task>, strange: HashSet<(Option<u32>, u32)>, dump: Dump, finished: Sender<Finished>, /// The number of the last command taken from each channel, and the channels that are being read now.
    taken: [u32; 32], busy: u32, /// The last command was a picture for the screen.
    shows: Option<(Size, Changed)>, trial: Option<PathBuf> }

impl Worker {
    fn run(mut self, kicks: Receiver<(u32, Option<Instant>)>) {
        const SOON: Duration = Duration::from_millis(1);
        let (mut last, mut looked, mut unsure) = (Instant::now(), Instant::now(), false);
        loop {
            let channel = kicks.recv_timeout(if unsure { SOON } else { Duration::from_millis(100) }).map(|(c, since)| { times::end(Stage::Kick, since); c });
            if channel == Err(RecvTimeoutError::Disconnected) { return; }
            let Some(gpu) = self.gpu.upgrade() else { return };
            let Some(m) = gpu.machine.upgrade() else { return };
            // shortcut: only for 5 s after macOS's last command, so that the GPU can sleep while nothing happens; what comes next is 0.4 s late then. Longer if that is felt.
            if let Ok(channel) = channel { self.commands(&gpu, &m, channel, None); gpu.kicked.fetch_sub(1, SeqCst); last = Instant::now(); unsure = true; } else if !unsure && last.elapsed() < Duration::from_secs(5) { self.renderer.stay_awake(&Side { ram: &m.ram, tasks: &self.tasks }); }
            // The driver adds a command and then looks whether the one before was read; if it wasn't, it says nothing. Without a barrier in between it can see an old answer while this has just seen the channel empty. So all channels are looked at once more a moment later, or that command and macOS's screen would wait for good.
            if channel.is_err() || looked.elapsed() >= SOON {
                for c in Self::unread(&gpu, &m) { self.commands(&gpu, &m, c, None); }
                (looked, unsure) = (Instant::now(), channel.is_ok());
            }
            self.renderer.send();
        }
    }

    /// The channels with commands that weren't read.
    fn unread(gpu: &Gpu, m: &Machine) -> Vec<u32> {
        let r = gpu.registers.lock().unwrap();
        let (on, shared) = (get(&r, ON, 4) & 1 != 0, get(&r, SHARED, 4) << 12);
        drop(r);
        if !on || shared == 0 { return vec![]; }
        (1..32).filter(|&c| { let entry = shared + CHANNELS + c as u64 * 20 - 20; m.ram.u32(entry) != m.ram.u32(entry + 4) }).collect()
    }

    /// Takes the commands that the driver has put into a channel. Channel 0 is the queue of the registers.
    /// `until`: only up to this command.
    fn commands(&mut self, gpu: &Gpu, m: &Machine, channel: u32, until: Option<u32>) {
        let r = gpu.registers.lock().unwrap();
        let reg = |at| get(&r[..], at, 4);
        if reg(ON) & 1 == 0 || self.busy >> channel & 1 != 0 { return; }
        self.busy |= 1 << channel;
        let commands = (reg(QUEUE) << 12) + reg(START);
        // For each channel: written, read, unknown, its number, the page that lists its pages.
        let entry = (reg(SHARED) << 12) + CHANNELS + (channel as u64).max(1) * 20 - 20;
        let list = (m.ram.u32(entry + 16) as u64) << 12;
        let size = if channel == 0 { reg(LENGTH).saturating_sub(reg(START)) } else { (0..1024).take_while(|i| m.ram.u32(list + i * 4) != 0).count() as u64 * 4096 };
        drop(r);
        let word = |at: u64| m.ram.u32(if channel == 0 { commands + at } else { ((m.ram.u32(list + at / 4096 * 4) as u64) << 12) + at % 4096 });
        while until.is_none_or(|n| (n.wrapping_sub(self.taken[channel as usize]) as i32) > 0) {
            // The driver says nothing about a command that it adds before the last one was read. So this looks again after each, and only once the driver can see that it was read.
            fence(SeqCst);
            let (written, read) = if channel == 0 { let r = gpu.registers.lock().unwrap(); (get(&r, WRITTEN, 4) as u32, get(&r, READ, 4) as u32) } else { (m.ram.u32(entry), m.ram.u32(entry + 4)) };
            if read == written { break; }
            let c = Command::read(read, written, size, word);
            let done = if let Some(c) = &c {
                if self.dump.is_some() { crate::note!("gpu: channel {channel} command {}: {:#x} {}", c.number, c.what, c.body.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ")); }
                for &(other, number) in &c.after { self.first(gpu, m, other, number); }
                let which = Which { channel, number: c.number, what: c.what, first: c.body.first().copied().unwrap_or(0) };
                gpu.now(0, Some(which));
                let ticket = if channel == DISPLAY { self.display(gpu, &m.ram, c) } else { self.command(&m.ram, channel, c) };
                gpu.now(0, None);
                self.taken[channel as usize] = c.number;
                Some((which, ticket, self.shows.take()))
            } else { crate::note!("gpu: channel {channel}: no command at {read:#x}, written up to {written:#x}, size {size:#x}"); None };
            let next = c.map_or(written, |c| c.next);
            if channel == 0 { put(&mut gpu.registers.lock().unwrap(), READ, 4, next as u64); } else { m.ram.write(entry + 4, &next.to_le_bytes()); }
            // Each channel's commands are finished in their order, and only after the driver can see that they were read.
            if let Some((which, ticket, picture)) = done {
                let mut waiting = gpu.waiting.lock().unwrap();
                if ticket.is_none() && waiting[channel as usize] == 0 { drop(waiting); gpu.finish(channel, which.number); } else { waiting[channel as usize] += 1; let _ = self.finished.send((which, ticket, picture, times::start())); }
            }
        }
        self.busy &= !(1 << channel);
    }

    /// Takes another channel's commands up to this one, which has to come first. The GPU does everything in the order it is taken here.
    fn first(&mut self, gpu: &Gpu, m: &Machine, channel: u32, number: u32) {
        let Some(&taken) = self.taken.get(channel as usize) else { return };
        if (number.wrapping_sub(taken) as i32) <= 0 { return; }
        self.commands(gpu, m, channel, Some(number));
        if (number.wrapping_sub(self.taken[channel as usize]) as i32) > 0 { crate::note!("gpu: command {number} of channel {channel} should come first, but isn't there"); }
    }

    /// Does one command. The ticket: it is finished when the GPU has done that.
    fn command(&mut self, ram: &Ram, channel: u32, c: &Command) -> Option<Ticket> {
        let r = &mut self.renderer;
        match (c.what, &c.body[..]) {
            (NEW_TASK, &[number, _, _, page]) => { r.forget_task(number >> 1); self.tasks.insert(number >> 1, Task { page, heap: 0, heap_size: 0 }); }   // bit 0: macOS's own task
            (HEAP, &[task, page, size]) => if let Some(t) = self.tasks.get_mut(&task) { (t.heap, t.heap_size) = ((page as u64) << 12, size); }
            (END_TASK, &[task]) => { self.tasks.remove(&task); r.forget_task(task); return Some(r.ticket()); }
            (WORK, _) => { self.work(ram, c); return Some(self.renderer.ticket()); }
            (MAPPED, &[task, ..]) => r.look_ahead(&Side { ram, tasks: &self.tasks }, task),
            (UNMAPPED, &[task, low, high, len, len_high]) => { r.unmapped(task, long(low, high), long(len, len_high)); return Some(r.ticket()); }
            (END_OBJECT, &[task, object]) => r.forget(task, object),
            // The memory of a shader may go before its pipeline is first used.
            (END_STATE, &[task, _, _, object]) => { r.look_ahead(&Side { ram, tasks: &self.tasks }, task); r.forget(task, object); }
            (END_PICTURE, &[picture, ..]) => r.forget(0, picture),
            (BACK, &[task, object]) => r.changed(task, object),
            (CHANGED, [task, _, pictures @ ..]) => for p in pictures.chunks(2) { r.changed(*task, p[0]); }
            (SHOW, [task, _, objects @ ..]) => { r.show(&Side { ram, tasks: &self.tasks }, *task, objects); return Some(r.ticket()); }
            (DEVICE_INFO, &[_, bytes, page]) => { ram.write((page as u64) << 12, &pairs(&info(&r.vulkan), bytes.min(4096) as usize)); }
            (PIPELINE_INFO, &[task, object, _, _, low, high]) => {
                let [most, together, memory] = r.about_pipeline(&Side { ram, tasks: &self.tasks }, task, object);
                if !self.tasks.get(&task).is_some_and(|t| t.write(ram, long(low, high), &pairs(&[(1, most), (3, together), (4, memory)], 32))) { crate::note!("gpu: no room for the answer about a pipeline of task {task}"); }
            }
            _ if !known(channel, c.what) => self.strange(Some(channel), c.what, &c.body),
            _ => {}
        }
        None
    }

    /// The same for the display's channel.
    fn display(&mut self, gpu: &Gpu, ram: &Ram, c: &Command) -> Option<Ticket> {
        match (c.what, &c.body[..]) {
            (PLUG, &[0, page]) => {
                let page = (page as u64) << 12;
                if self.dump.is_some() { let mut b = [0; 0x300]; ram.read(page, &mut b); crate::note!("gpu: the display's page:{}", hex(words(&b))); }
                for (at, bytes) in about_display(&gpu.sizes, gpu.screen.rate) { ram.write(page + at, &bytes); }
                gpu.display.store(page, SeqCst);
                gpu.event(ram, ONLINE);
            }
            (PICTURE, &[0, picture, ..]) => return self.picture(gpu, ram, picture),
            (PICTURE_GAMMA, &[0, _, picture, low, high, ..]) => {
                // shortcut: macOS 26 sends no gamma table, even when a program sets one, so none is applied; to do if this line is ever in a log.
                if low | high != 0 { self.strange(Some(DISPLAY), c.what, &c.body); }
                return self.picture(gpu, ram, picture);
            }
            _ if !known(DISPLAY, c.what) => self.strange(Some(DISPLAY), c.what, &c.body),
            _ => {}
        }
        None
    }

    fn picture(&mut self, gpu: &Gpu, ram: &Ram, picture: u32) -> Option<Ticket> {
        let [w, h] = self.tasks.get(&0)?.object(ram, picture)?.picture(0)?.size;
        let size = Screen::place(w as usize, h as usize)?;
        let frames = &gpu.screen.frames;
        let to = Window { at: unsafe { frames.pixels().add(size.start) }, len: size.bytes()?.next_multiple_of(4096) as u64, writable: true, keep: Box::new(frames.clone()) };
        self.shows = self.renderer.screen(&Side { ram, tasks: &self.tasks }, picture, to).map(|c| (size, c));
        Some(self.renderer.ticket())
    }

    /// One line for each command that this doesn't know, the first time it comes. No channel: it was inside drawing work.
    fn strange(&mut self, channel: Option<u32>, what: u32, content: &[u32]) {
        if !self.strange.insert((channel, what)) { return; }
        crate::note!("gpu: unknown command {what:#x} {}:{}", channel.map_or("in drawing work".into(), |c| format!("on channel {c}")), hex(content.iter().copied().take(64)));
    }

    fn work(&mut self, ram: &Ram, c: &Command) {
        let Some(work) = Work::read(&c.body) else { crate::note!("gpu: drawing work {} isn't whole", c.number); return };
        if self.dump.is_some() { self.show_work(ram, &work, c.number); }
        self.renderer.work(&Side { ram, tasks: &self.tasks }, &work);
    }

    /// The content of the work, for the log.
    fn show_work(&mut self, ram: &Ram, work: &Work, number: u32) {
        let Some(&task) = self.tasks.get(&work.task) else { crate::note!("gpu: drawing work for task {}, which isn't there", work.task); return };
        if let Some(seen) = &mut self.dump { if let Some(t) = self.tasks.get(&0) { objects(ram, 0, t, seen, &self.trial); } objects(ram, work.task, &task, seen, &self.trial); }
        for &(at, len) in &work.pieces {
            let Some(b) = task.read(ram, at, len).map(|b| words(&b).collect::<Vec<_>>()) else { crate::note!("gpu: drawing work {number} of task {} can't be read at {at:#x}, {len:#x} bytes", work.task); continue };
            let Some(piece) = Piece::read(&b) else { continue };
            crate::note!("gpu:   {:?}, continues {}, more {}", piece.pass, piece.continues, piece.more);
            for (what, content) in &piece.commands {
                if name(*what).is_none() { self.strange(None, *what, content); }
                crate::note!("gpu:     {}, {what:#x}:{}", name(*what).map_or("unknown", |n| n.0), hex(content.iter().copied()));
            }
        }
    }
}

fn hex(words: impl Iterator<Item = u32>) -> String { words.map(|w| format!(" {w:x}")).collect() }

/// Logs a task's objects that are new or have changed since the last time.
fn objects(ram: &Ram, number: u32, task: &Task, seen: &mut HashMap<(u32, u32), (u32, Object)>, trial: &Option<PathBuf>) {
    for n in 1..task.objects() {
        let Some(o) = task.object(ram, n) else { seen.remove(&(number, n)); continue };
        if seen.get(&(number, n)).is_some_and(|s| s.0 == task.page && s.1 == o) { continue; }
        let content = o.buffer().filter(|b| !b.private).map(|b| task.read(ram, b.at, b.len).map_or("not mapped".into(), |b| format!("starts with{}, sum {:#x}", hex(words(&b).take(4)), words(&b).fold(0, u32::wrapping_add)))).unwrap_or_default();
        crate::note!("gpu:   task {number} object {n:#x}, kind {}:{} {content}", o.kind, hex(words(&o.about)));
        // A shader goes into a file of its own, for rwsm-gpu's tests.
        if let (6, [low, high, len, ..], Some(folder)) = (o.kind, &words(&o.about).collect::<Vec<_>>()[..], trial) {
            let folder = folder.join("shaders");
            if let Some(b) = task.read(ram, *low as u64 | (*high as u64) << 32, *len as u64) { let _ = std::fs::create_dir_all(&folder); let mark = b.iter().fold(0u32, |h, &b| (h ^ b as u32).wrapping_mul(0x0100_0193)); let _ = std::fs::write(folder.join(format!("{number}-{n}-{mark:08x}.metallib")), b); }
        }
        seen.insert((number, n), (task.page, o));
    }
}

/// Whether docs/rust-vm-engine-gpu.md says what this command of the driver itself means.
fn known(channel: u32, what: u32) -> bool {
    what == CANCELLED || match channel { 0 => [END_TASK, 0x30, HEAP, NEW_TASK, DEVICE_INFO].contains(&what), 1 => what == WORK, 2 => [UNMAPPED, END_OBJECT, END_STATE, END_PICTURE, MAPPED, PIPELINE_INFO, BACK].contains(&what), 4 => [CHANGED, SHOW].contains(&what), DISPLAY => [PLUG, 2, 4, 5, PICTURE, PICTURE_GAMMA].contains(&what), _ => false }
}

/// What the display's page says about it: where, and the bytes. The rest, such as its colours, stays as the driver writes it.
fn about_display(sizes: &[(u16, u16)], rate: u32) -> Vec<(u64, Vec<u8>)> {
    let mm = |pixels: u16| (pixels as u32 * 254 / 1090) as u16;   // 109 pixels an inch, so macOS takes it for a normal display and not for a Retina one
    let mut name = b"RWSM".to_vec();
    name.resize(14, 0);
    let two = |a: u16, b: u16| [a.to_le_bytes(), b.to_le_bytes()].concat();
    let &(w, h) = sizes.last().expect("at least the plain screen's");   // the largest, or macOS takes that one for a Retina display
    vec![
        (0x04, name), (0x14, two(mm(w), mm(h))),
        (0x18, two(0, 0)),   // no pointer of its own: macOS draws it into the picture, as on the plain screen
        (0x1c, 1u32.to_le_bytes().to_vec()),   // takes gamma tables
        (0x200, 1u32.to_le_bytes().to_vec()), (0x208, (sizes.len() as u16).to_le_bytes().to_vec()),   // the first list of sizes
        (0x210, sizes.iter().flat_map(|&(w, h)| [two(w, h), (rate << 16).to_le_bytes().to_vec(), vec![0; 8]].concat()).collect()),
    ]
}

/// An answer as the driver reads it: a field's number and its value, then zeros up to `bytes`, which also end the list.
fn pairs(list: &[(u32, u32)], bytes: usize) -> Vec<u8> {
    let mut b: Vec<u8> = list.iter().flat_map(|&(field, value)| [field.to_le_bytes(), value.to_le_bytes()].concat()).collect();
    b.resize(bytes, 0);
    b
}

/// What the driver asks for. `number` counts a channel's commands.
#[derive(Debug, PartialEq)]
struct Command { what: u32, number: u32, body: Vec<u32>, next: u32, /// Commands of other channels that have to be done before: channel, number.
    after: Vec<(u32, u32)> }

impl Command {
    /// The command at `read` of a ring of `size` bytes. `read` and `written` only count up, also past the ring's end. None: what is there isn't one, or it reaches past what is written.
    fn read(read: u32, written: u32, size: u64, word: impl Fn(u64) -> u32) -> Option<Command> {
        let there = written.wrapping_sub(read);
        if there < 12 || there as u64 > size { return None; }
        let word = |at: u32| word((read as u64 + at as u64) % size);
        let len = word(4);
        if len < 12 || len % 4 != 0 || len > there { return None; }
        // The upper half of the first word: how many commands of other channels have to be done first. Only 1 was seen.
        let start = 12 + (word(0) >> 16) * 8;
        if start > len { return None; }
        Some(Command { what: word(0) & 0xffff, number: word(8), body: (start..len).step_by(4).map(word).collect(), next: read.wrapping_add(len), after: (12..start).step_by(8).map(|at| (word(at), word(at + 4))).collect() })
    }
}

impl Device for Gpu {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        let mut r = self.registers.lock().unwrap();
        let v = get(&r, offset, size);
        if [DONE, FAULTS, DISPLAYS].contains(&offset) { put(&mut r, offset, 4, 0); }
        drop(r);
        self.log(false, offset, size, v);
        v
    }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        self.log(true, offset, size, value);
        put(&mut self.registers.lock().unwrap(), offset, size, value);
        let channel = match offset { WRITTEN => 0, KICK if (1..32).contains(&value) => value as u32, AGAIN => { crate::note!("gpu: macOS gave up waiting for channel {value}"); return } _ => return };
        self.kicked.fetch_add(1, SeqCst);
        let _ = self.kicks.lock().unwrap().send((channel, times::start()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_whole_commands() {
        // As the driver wrote them: a task, its heap, a channel.
        let ring = [0x38, 28, 1, 1, 0, 4, 0x12533f, 0x33, 24, 2, 0, 1, 0x100000, 0x30, 16, 3, 1u32];
        let size = ring.len() as u32 * 4;
        let read = |at, written| Command::read(at, written, size as u64, |at| ring.get(at as usize / 4).copied().unwrap_or(0));
        assert_eq!(read(0, 28), Some(Command { what: 0x38, number: 1, body: vec![1, 0, 4, 0x12533f], next: 28, after: vec![] }));
        assert_eq!(read(52, size), Some(Command { what: 0x30, number: 3, body: vec![1], next: size, after: vec![] }));
        assert_eq!(read(size, size + 28), Some(Command { what: 0x38, number: 1, body: vec![1, 0, 4, 0x12533f], next: size + 28, after: vec![] }));   // the ring's start again
        assert_eq!([read(0, 24), read(28, 32), read(12, size), read(4, 0), read(0, size + 4), read(8, size)], [const { None }; 6]);
        assert_eq!(Command::read(0, 12, 0, |_| 12), None);
        // Work that has to wait for command 6 of channel 2, and one that says it waits for more than fits.
        let ring = [0x10037, 24, 1, 2, 6, 5u32];
        assert_eq!(Command::read(0, 24, 24, |at| ring[at as usize / 4]), Some(Command { what: 0x37, number: 1, body: vec![5], next: 24, after: vec![(2, 6)] }));
        assert_eq!(Command::read(0, 24, 24, |at| [0x20037, 24, 1, 2, 6, 5][at as usize / 4]), None);
        // One that starts at the ring's end and goes on at its start.
        let ring = [4, 7, 9, 0x20, 16];
        assert_eq!(Command::read(12, 28, 20, |at| ring[at as usize / 4]), Some(Command { what: 0x20, number: 4, body: vec![7], next: 28, after: vec![] }));
    }

    /// The driver adds a command, then looks whether the one before was read, and says nothing if it wasn't. RWSM does the same the other way round, so both can miss each other. macOS's screen then stood still for good.
    #[test]
    fn finds_commands_that_nobody_announced() {
        let Ok(renderer) = renderer("", std::env::temp_dir().join("rwsm-no-shaders")) else { return println!("no GPU here") };
        let m = Arc::new(Machine::new(1, 64 << 20).unwrap());
        let f = Gpu::function(&m, &Screen::new((640, 480), None, 60, Arc::new(rwsm_runtime::vm::frames::Frames::new(std::process::id()).unwrap())), renderer, None).unwrap();
        let set = |at, v| f.registers.as_ref().unwrap().write(0, at, 4, v);
        let put = |at: u64, words: &[u32]| for (i, w) in words.iter().enumerate() { m.ram.write(at + i as u64 * 4, &w.to_le_bytes()); };
        // Channel 2: its pages are listed in page 3, the only one is page 4.
        put(0x3000, &[4]);
        put(0x4000, &[CANCELLED, 12, 7]);
        put(0x2000 + CHANNELS + 20, &[12, 0, 0, 2, 3]);
        for (at, v) in [(QUEUE, 1), (SHARED, 2), (ON, 1)] { set(at, v); }
        let start = Instant::now();
        while m.ram.u32(0x1008) != 7 { assert!(start.elapsed() < Duration::from_secs(1), "nobody read it"); std::thread::sleep(Duration::from_millis(1)); }
    }

    #[test]
    fn describes_the_display() {
        let mut page = [0xffu8; 0x300];
        for (at, b) in about_display(&[(1280, 720), (2560, 1440)], 180) { page[at as usize..][..b.len()].copy_from_slice(&b); }
        assert_eq!((&page[4..9], page[0x12]), (&b"RWSM\0"[..], 0xff));   // its number is the driver's
        let two = |at: usize| u16::from_le_bytes([page[at], page[at + 1]]);
        assert_eq!(([two(0x14), two(0x16)], [two(0x18), two(0x1a)]), ([596, 335], [0, 0]));   // a 27 inch one
        assert_eq!((two(0x208), [0x210, 0x220].map(|at| [two(at), two(at + 2), two(at + 4), two(at + 6)]), page[0x230]), (2, [[1280, 720, 0, 180], [2560, 1440, 0, 180]], 0xff));
    }

    #[test]
    fn tells_what_it_can_do() {
        let b = pairs(&[(1, 4), (40, 256)], 512);
        assert_eq!((b.len(), &b[..8], &b[8..24]), (512, &[1, 0, 0, 0, 4, 0, 0, 0][..], &[40, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..]));   // ends with 0
        assert_eq!(pairs(&[(1, 4), (40, 256)], 12).len(), 12);   // the room comes from macOS
    }
}
