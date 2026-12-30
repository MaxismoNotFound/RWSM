//! Virtio 1.x over PCI: how macOS's own drivers reach the disk and the network.
use crate::bus::{get, put, Device};
use crate::hv::Machine;
use crate::pci::{About, Bar, Function, Msix, MSIX_BAR};
use std::sync::atomic::{fence, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};

/// What makes a virtio device this device.
pub trait Kind: Send + Sync {
    /// Virtio's number for it, its PCI class and its number of queues.
    fn about(&self) -> (u16, u32, usize);
    fn features(&self) -> u64;
    fn config(&self) -> Vec<u8>;
    /// The driver is ready, with the features it chose.
    fn start(&self, _features: u64) {}
    /// The driver is gone: requests that wait for something have to be given back now.
    fn stop(&self) {}
    /// The driver put something into this queue.
    fn kick(&self, queue: usize);
}

pub const INDIRECT: u64 = 1 << 28;
pub const EVENT_IDX: u64 = 1 << 29;
const VERSION_1: u64 = 1 << 32;

const MAX_SIZE: u16 = 256;
const NO_VECTOR: u16 = 0xffff;

/// One queue of requests in the VM's memory.
pub struct Queue { machine: std::sync::Weak<Machine>, msix: Arc<Msix>, state: Mutex<Ring>, idle: Condvar }
struct Ring { size: u16, on: bool, vector: u16, descriptors: u64, available: u64, used: u64, next: u16, done: u16, told: u16, events: bool, out: u32 }

/// A request: pieces of memory that the device reads, then those it writes.
pub struct Request { head: u16, pub read: Vec<(*mut u8, usize)>, pub write: Vec<(*mut u8, usize)> }
unsafe impl Send for Request {}

impl Queue {
    fn new(machine: &Arc<Machine>, msix: &Arc<Msix>) -> Arc<Queue> { Arc::new(Queue { machine: Arc::downgrade(machine), msix: msix.clone(), state: Mutex::new(Ring::new()), idle: Condvar::new() }) }

    /// The next request, if there is one. It has to be given back with `done`.
    pub fn next(&self) -> Option<Request> {
        let m = self.machine.upgrade()?;
        let mut r = self.state.lock().unwrap();
        if !r.on { return None; }
        let ram = &m.ram;
        let index = |at: u64| u16::from_le_bytes(ram.bytes(at));
        if index(r.available + 2) == r.next {
            if r.events { ram.write(r.used + 4 + r.size as u64 * 8, &r.next.to_le_bytes()); }   // ring me from here on
            fence(SeqCst);
            if index(r.available + 2) == r.next { return None; }
        }
        fence(SeqCst);
        let head = index(r.available + 4 + (r.next % r.size) as u64 * 2);
        r.next = r.next.wrapping_add(1);
        r.out += 1;
        let mut request = Request { head, read: Vec::new(), write: Vec::new() };
        let (mut table, mut size, mut i) = (r.descriptors, r.size as u32, head as u32);
        for _ in 0..1024 {
            if i >= size { break; }
            let d: [u8; 16] = ram.bytes(table + i as u64 * 16);
            let (address, len, flags, next) = (get(&d, 0, 8), get(&d, 8, 4), get(&d, 12, 2), get(&d, 14, 2) as u32);
            if flags & 4 != 0 { (table, size, i) = (address, (len / 16) as u32, 0); continue; }
            let Some(memory) = ram.at(address, len) else { crate::note!("a virtio request points outside the memory: {address:#x}+{len:#x}"); break };
            if flags & 2 != 0 { &mut request.write } else { &mut request.read }.push((memory, len as usize));
            if flags & 1 == 0 { break; }
            i = next;
        }
        Some(request)
    }

    /// Gives requests back, each with the number of bytes written into it, and interrupts if macOS wants that.
    pub fn done(&self, requests: impl IntoIterator<Item = (Request, u32)>) {
        let Some(m) = self.machine.upgrade() else { return };
        let mut r = self.state.lock().unwrap();
        let mut any = false;
        for (request, len) in requests {
            r.out -= 1;
            if !r.on { continue; }
            let at = r.used + 4 + (r.done % r.size) as u64 * 8;
            m.ram.write(at, &[(request.head as u32).to_le_bytes(), len.to_le_bytes()].concat());
            r.done = r.done.wrapping_add(1);
            any = true;
        }
        self.idle.notify_all();
        if !any { return; }
        fence(SeqCst);
        m.ram.write(r.used + 2, &r.done.to_le_bytes());
        fence(SeqCst);
        let wanted = if r.events {
            let event = u16::from_le_bytes(m.ram.bytes(r.available + 4 + r.size as u64 * 2));
            r.done.wrapping_sub(event).wrapping_sub(1) < r.done.wrapping_sub(r.told)
        } else { m.ram.bytes::<2>(r.available)[0] & 1 == 0 };
        r.told = r.done;
        if wanted && r.vector != NO_VECTOR { self.msix.fire(r.vector); }
    }

    /// Turns the queue off and waits until no thread works on a request any more.
    fn reset(&self) {
        let mut r = self.state.lock().unwrap();
        r.on = false;
        while r.out > 0 { r = self.idle.wait(r).unwrap(); }
        *r = Ring::new();
    }
}
impl Ring {
    fn new() -> Ring { Ring { size: MAX_SIZE, on: false, vector: NO_VECTOR, descriptors: 0, available: 0, used: 0, next: 0, done: 0, told: 0, events: false, out: 0 } }
}

/// The registers of a virtio device.
pub struct Transport { kind: Arc<dyn Kind>, queues: Vec<Arc<Queue>>, state: Mutex<Common> }
#[derive(Default)]
struct Common { offered: u32, chosen: u32, features: u64, config_vector: u16, status: u8, queue: u16 }

// Where each group of registers is in the BAR.
const ISR: u64 = 0x1000;
const CONFIG: u64 = 0x2000;
const NOTIFY: u64 = 0x3000;

const DRIVER_OK: u8 = 4;

impl Transport {
    /// The device's queues, for the threads that work on them; and its place on the PCI bus.
    pub fn new(machine: &Arc<Machine>, queues: usize) -> (Vec<Arc<Queue>>, Arc<Msix>) {
        let msix = Msix::new(machine, queues + 1);
        ((0..queues).map(|_| Queue::new(machine, &msix)).collect(), msix)
    }

    pub fn function(machine: &Arc<Machine>, kind: Arc<dyn Kind>, queues: Vec<Arc<Queue>>, msix: Arc<Msix>) -> Arc<Function> {
        let (number, class, count) = kind.about();
        assert_eq!(count, queues.len());
        let group = |kind: u8, offset: u64, size: u32, more: &[u8]| [&[9, 0, 16 + more.len() as u8, kind, 4, 0, 0, 0][..], &(offset as u32).to_le_bytes(), &size.to_le_bytes(), more].concat();
        let groups = [group(1, 0, 0x1000, &[]), group(3, ISR, 0x1000, &[]), group(4, CONFIG, 0x1000, &[]), group(2, NOTIFY, 0x1000, &4u32.to_le_bytes())];
        let about = About { vendor: 0x1af4, device: 0x1040 + number, subsystem: (0x1af4, 0x40 + number), class, revision: 1 };
        let registers = Arc::new(Transport { kind, queues, state: Mutex::default() });
        Function::new(machine, about, [None, Some(Bar::Mem(MSIX_BAR)), None, None, Some(Bar::Mem64(0x4000)), None], Some(registers), Some((1, msix)), &groups)
    }

    fn offered(&self) -> u64 { self.kind.features() | VERSION_1 | INDIRECT | EVENT_IDX }

    fn common(&self) -> [u8; 0x38] {
        let s = self.state.lock().unwrap();
        let mut b = [0u8; 0x38];
        put(&mut b, 0, 4, s.offered as u64);
        if s.offered < 2 { put(&mut b, 4, 4, self.offered() >> (s.offered * 32) & 0xffff_ffff); }
        put(&mut b, 8, 4, s.chosen as u64);
        if s.chosen < 2 { put(&mut b, 12, 4, s.features >> (s.chosen * 32) & 0xffff_ffff); }
        put(&mut b, 0x10, 2, s.config_vector as u64);
        put(&mut b, 0x12, 2, self.queues.len() as u64);
        b[0x14] = s.status;
        put(&mut b, 0x16, 2, s.queue as u64);
        if let Some(q) = self.queues.get(s.queue as usize) {
            let r = q.state.lock().unwrap();
            put(&mut b, 0x18, 2, r.size as u64);
            put(&mut b, 0x1a, 2, r.vector as u64);
            put(&mut b, 0x1c, 2, r.on as u64);
            put(&mut b, 0x1e, 2, s.queue as u64);
            for (at, v) in [(0x20, r.descriptors), (0x28, r.available), (0x30, r.used)] { put(&mut b, at, 8, v); }
        }
        b
    }

    fn set_common(&self, offset: u64, size: u8, value: u64) {
        let mut s = self.state.lock().unwrap();
        match offset {
            0 => s.offered = value as u32,
            8 => s.chosen = value as u32,
            0xc if s.chosen < 2 => { let shift = s.chosen * 32; s.features = s.features & !(0xffff_ffff << shift) | value << shift; }
            0x10 => s.config_vector = value as u16,
            0x14 => {
                let status = value as u8;
                if status == 0 { *s = Common::default(); drop(s); self.kind.stop(); for q in &self.queues { q.reset(); } return; }
                // Feature bits that weren't offered: the driver sees that FEATURES_OK doesn't stay.
                let bad = status & 8 != 0 && s.features & !self.offered() != 0;
                let starts = status & DRIVER_OK != 0 && s.status & DRIVER_OK == 0;
                s.status = if bad { status & !8 } else { status };
                let features = s.features;
                drop(s);
                if starts {
                    for q in &self.queues { q.state.lock().unwrap().events = features & EVENT_IDX != 0; }
                    self.kind.start(features);
                    for i in 0..self.queues.len() { self.kind.kick(i); }
                }
            }
            0x16 => s.queue = value as u16,
            _ => {
                let Some(q) = self.queues.get(s.queue as usize) else { return };
                let mut r = q.state.lock().unwrap();
                let place = |at: u64, field: &mut u64| { let mut b = field.to_le_bytes(); put(&mut b, offset - at, size, value); *field = u64::from_le_bytes(b); };
                match offset {
                    0x18 if (value as u16).is_power_of_two() && value <= MAX_SIZE as u64 => r.size = value as u16,
                    0x1a => r.vector = value as u16,
                    0x1c => r.on = value == 1,
                    0x20..=0x27 => place(0x20, &mut r.descriptors),
                    0x28..=0x2f => place(0x28, &mut r.available),
                    0x30..=0x37 => place(0x30, &mut r.used),
                    _ => {}
                }
            }
        }
    }
}

impl Device for Transport {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        match offset {
            0..=0x37 => get(&self.common(), offset, size),
            CONFIG..NOTIFY => get(&self.kind.config(), offset - CONFIG, size),
            _ => 0,   // the interrupt status stays 0: interrupts are messages
        }
    }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        match offset {
            0..=0x37 => self.set_common(offset, size, value),
            NOTIFY.. => { let queue = (offset - NOTIFY) as usize / 4; if queue < self.queues.len() && self.state.lock().unwrap().status & DRIVER_OK != 0 { self.kind.kick(queue); } }
            _ => {}
        }
    }
}

/// Copies between the pieces of a request and one block. Gives the bytes copied.
pub fn gather(pieces: &[(*mut u8, usize)], skip: usize, to: &mut [u8]) -> usize { walk(pieces, skip, to.len(), |guest, at, n| unsafe { std::ptr::copy_nonoverlapping(guest, to.as_mut_ptr().add(at), n) }) }
pub fn scatter(pieces: &[(*mut u8, usize)], skip: usize, from: &[u8]) -> usize { walk(pieces, skip, from.len(), |guest, at, n| unsafe { std::ptr::copy_nonoverlapping(from.as_ptr().add(at), guest, n) }) }

fn walk(pieces: &[(*mut u8, usize)], mut skip: usize, len: usize, mut copy: impl FnMut(*mut u8, usize, usize)) -> usize {
    let mut at = 0;
    for &(p, size) in pieces {
        if skip >= size { skip -= size; continue; }
        let n = (size - skip).min(len - at);
        copy(unsafe { p.add(skip) }, at, n);
        skip = 0;
        at += n;
        if at == len { break; }
    }
    at
}

pub fn length(pieces: &[(*mut u8, usize)]) -> usize { pieces.iter().map(|p| p.1).sum() }
