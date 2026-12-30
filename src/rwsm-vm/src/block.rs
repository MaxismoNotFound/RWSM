//! The Mac's disks, as virtio devices.
use rwsm_runtime::vm::image::{is_zero, Disk};
use crate::virtio::{gather, length, scatter, Kind, Queue, Request};
use std::sync::{Arc, Condvar, Mutex};

pub struct Block { disk: Arc<Disk>, queue: Arc<Queue>, work: Arc<(Mutex<Work>, Condvar)>, threads: Mutex<Vec<std::thread::JoinHandle<()>>> }
#[derive(Default)]
struct Work { rings: usize, end: bool }

/// Requests that are worked on at the same time.
const THREADS: usize = 8;
const DISCARD_SECTORS: u32 = 1 << 21;   // 1 GB

impl Block {
    pub fn new(disk: Arc<Disk>, queue: Arc<Queue>, name: &'static str) -> Arc<Block> {
        let b = Arc::new(Block { disk, queue, work: Default::default(), threads: Default::default() });
        *b.threads.lock().unwrap() = (0..THREADS).map(|_| {
            let (disk, queue, work) = (b.disk.clone(), b.queue.clone(), b.work.clone());
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                loop {
                    {
                        let mut w = work.0.lock().unwrap();
                        while w.rings == 0 && !w.end { w = work.1.wait(w).unwrap(); }
                        if w.end { return; }
                        w.rings -= 1;
                    }
                    while let Some(request) = queue.next() {
                        // There may be more: another thread looks after them meanwhile.
                        { let mut w = work.0.lock().unwrap(); if w.rings == 0 { w.rings = 1; work.1.notify_one(); } }
                        let len = serve(&disk, name, &request, &mut buffer);
                        queue.done([(request, len)]);
                    }
                }
            })
        }).collect();
        b
    }

    pub fn end(&self) {
        self.work.0.lock().unwrap().end = true;
        self.work.1.notify_all();
        for t in self.threads.lock().unwrap().drain(..) { let _ = t.join(); }
    }
}

/// Long runs of zeros take no space: "Free up space" fills macOS's free space with them.
fn write(disk: &Disk, offset: u64, from: &[u8]) -> std::io::Result<()> {
    let end = offset.checked_add(from.len() as u64);
    if from.len() >= 1 << 16 && end.is_some_and(|end| end <= disk.size()) && is_zero(from) { disk.discard(offset, from.len() as u64, true) } else { disk.write(offset, from) }
}

/// Carries out one request. Gives the number of bytes written into the VM's memory.
fn serve(disk: &Disk, name: &str, r: &Request, buffer: &mut Vec<u8>) -> u32 {
    let mut head = [0u8; 16];
    let room = length(&r.write);
    if gather(&r.read, 0, &mut head) < 16 || room == 0 { return 0; }
    let kind = u32::from_le_bytes(head[..4].try_into().unwrap());
    let sector = u64::from_le_bytes(head[8..].try_into().unwrap());
    let offset = sector.saturating_mul(512);
    const UNSUPPORTED: u8 = 2;
    let mut written = 1;
    let result = match kind {
        0 => {
            let len = room - 1;
            written += len as u32;
            if offset.saturating_add(len as u64) > disk.size() { Err(std::io::ErrorKind::UnexpectedEof.into()) }
            else if r.write[0].1 >= len { disk.read(offset, unsafe { std::slice::from_raw_parts_mut(r.write[0].0, len) }) }
            else { buffer.resize(len, 0); disk.read(offset, buffer).map(|()| { scatter(&r.write, 0, buffer); }) }
        }
        1 => {
            let len = length(&r.read) - 16;
            if let [(_, 16), (p, _)] = r.read[..] { write(disk, offset, unsafe { std::slice::from_raw_parts(p, len) }) }
            else { buffer.resize(len, 0); gather(&r.read, 16, buffer); write(disk, offset, buffer) }
        }
        4 => disk.flush(),
        8 => { let id: Vec<u8> = name.bytes().chain(std::iter::repeat(0)).take(20.min(room - 1)).collect(); written += scatter(&r.write, 0, &id) as u32; Ok(()) }
        11 | 13 => {
            let mut ranges = vec![0; length(&r.read) - 16];
            gather(&r.read, 16, &mut ranges);
            ranges.chunks_exact(16).try_for_each(|c| disk.discard(u64::from_le_bytes(c[..8].try_into().unwrap()).saturating_mul(512), u32::from_le_bytes(c[8..12].try_into().unwrap()) as u64 * 512, kind == 13))
        }
        _ => { scatter(&r.write, room - 1, &[UNSUPPORTED]); return written; }
    };
    if let Err(e) = &result { crate::note!("{name}: request {kind} at {offset:#x} failed: {e}"); }
    scatter(&r.write, room - 1, &[result.is_err() as u8]);
    written
}

impl Kind for Block {
    fn about(&self) -> (u16, u32, usize) { (2, 0x010000, 1) }
    fn features(&self) -> u64 {
        const SEG_MAX: u64 = 1 << 2;
        const READ_ONLY: u64 = 1 << 5;
        const BLOCK_SIZE: u64 = 1 << 6;
        const FLUSH: u64 = 1 << 9;
        const DISCARD: u64 = 1 << 13;
        const WRITE_ZEROES: u64 = 1 << 14;
        SEG_MAX | BLOCK_SIZE | FLUSH | if self.disk.writable() { DISCARD | WRITE_ZEROES } else { READ_ONLY }
    }
    fn config(&self) -> Vec<u8> {
        let mut c = vec![0; 60];
        c[..8].copy_from_slice(&(self.disk.size() / 512).to_le_bytes());
        c[12..16].copy_from_slice(&254u32.to_le_bytes());   // pieces of one request
        c[20..24].copy_from_slice(&512u32.to_le_bytes());
        // Discards and zeros: the largest range, one or more per request, in 64 KB.
        for (at, v) in [(36, DISCARD_SECTORS), (40, 16), (44, 128), (48, DISCARD_SECTORS), (52, 16)] { c[at..at + 4].copy_from_slice(&v.to_le_bytes()); }
        c[56] = 1;
        c
    }
    fn kick(&self, _: usize) { self.work.0.lock().unwrap().rings += 1; self.work.1.notify_one(); }
}
