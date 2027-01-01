//! The plain screen: the simple display adapter that UEFI and macOS draw into without a graphics driver. Once the graphics device (gpu.rs) has a picture, that one is shown instead.
use crate::bus::{get, put, Device};
use crate::hv::Machine;
use crate::pci::{About, Bar, Function};
use rwsm_runtime::vm::frames::{self, Frames, Size};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MEMORY: u32 = frames::MEMORY as u32;

/// What an app or a test can take a picture of.
pub struct Screen { pub size: (u16, u16), /// The large desktop that the service wants for app windows.
    pub desktop: Option<(u16, u16)>, /// Pictures a second that the graphics device offers. The plain screen has 60.
    pub rate: u32, pub frames: Arc<Frames>, registers: Mutex<[u16; 11]>, edid: [u8; 128], /// The graphics device draws.
    left: AtomicBool }

// The registers of the "Bochs" display interface.
const WIDTH: usize = 1;
const HEIGHT: usize = 2;
const DEPTH: usize = 3;
const ENABLE: usize = 4;
const LINE: usize = 6;
const X: usize = 8;
const Y: usize = 9;

impl Screen {
    pub fn new(size: (u16, u16), desktop: Option<(u16, u16)>, rate: u32, frames: Arc<Frames>) -> Arc<Screen> {
        let mut registers = [0; 11];
        registers[0] = 0xb0c5;
        registers[10] = (MEMORY >> 16) as u16;
        frames.set_size(Size::default());
        Arc::new(Screen { size, desktop, rate, frames, registers: Mutex::new(registers), edid: edid(size), left: AtomicBool::new(false) })
    }

    pub fn function(self: &Arc<Screen>, machine: &Arc<Machine>) -> Arc<Function> {
        let about = About { vendor: 0x1234, device: 0x1111, subsystem: (0x1af4, 0x1100), class: 0x030000, revision: 2 };
        Function::new(machine, about, [Some(Bar::Ram(self.frames.pixels(), MEMORY)), None, Some(Bar::Mem(0x1000)), None, None, None], Some(self.clone()), None, &[])
    }

    /// The picture: width, height and its pixels as red, green, blue.
    pub fn picture(&self) -> (usize, usize, Vec<u8>) {
        let Size { w, h, line, start } = self.frames.size();
        if w == 0 { return (720, 400, vec![0; 720 * 400 * 3]); }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            let from = start + y * line * 4;
            for x in 0..w { let p = unsafe { self.frames.pixels().add(from + x * 4).cast::<u32>().read_volatile() }; rgb.extend([(p >> 16) as u8, (p >> 8) as u8, p as u8]); }
        }
        (w, h, rgb)
    }

    /// The place for the graphics device's picture: at the end, because the plain screen's is at the start.
    /// shortcut: the two overlap from about 3840 x 2160 on, where macOS could draw into the picture through the plain screen, and that stays until the pixels change; more memory for both if that is ever seen.
    pub fn place(w: usize, h: usize) -> Option<Size> {
        let bytes = w.checked_mul(h)?.checked_mul(4)?.next_multiple_of(4096);
        Some(Size { w, h, line: w, start: frames::MEMORY.checked_sub(bytes)? }).filter(|s| s.bytes().is_some())
    }
    /// The graphics device has put a picture there, and these of its pages changed. From now on the plain screen isn't shown.
    pub fn shown(&self, size: Size, changed: impl Iterator<Item = bool>) {
        let r = self.registers.lock().unwrap();
        self.left.store(true, SeqCst);
        if size != self.frames.size() { return self.frames.set_size(size); }
        drop(r);
        let (first, page) = (size.start / 4096 & !63, size.start / 4096 & 63);
        let mut pages = vec![0u64; frames::MEMORY / 4096 / 64 - first / 64];
        for (n, _) in changed.enumerate().filter(|c| c.1) { pages[(page + n) / 64] |= 1 << ((page + n) % 64); }
        if self.frames.mark(first, &pages) { self.frames.tell(); }
    }

    /// Tells the service of changes, on a thread of its own, when it asks for them.
    pub fn watch(self: &Arc<Screen>, machine: &Arc<Machine>, function: Arc<Function>) -> std::thread::JoinHandle<()> {
        let (s, m) = (self.clone(), machine.clone());
        std::thread::spawn(move || loop {
            s.frames.wait_for_question();
            loop {
                std::thread::sleep(Duration::from_millis(if m.stop.paused() || s.left.load(SeqCst) { 100 } else { 8 }));
                if m.stop.wait(Duration::ZERO).is_some() { return; }
                if s.look(&m, &function) { s.frames.tell(); break; }
            }
        })
    }
    /// Ends that thread, once the VM has ended.
    pub fn wake(&self) { self.frames.ask(); }

    /// Whether macOS drew something since the last time.
    fn look(&self, m: &Machine, function: &Function) -> bool {
        if self.left.load(SeqCst) { return false; }
        let size = self.frames.size();
        let (Some(at), Some(bytes)) = (function.place_of(0), size.bytes()) else { return false };
        let (first, last) = (size.start / 4096 & !63, (size.start + bytes - 1) / 4096);
        // Not known: the service compares it all, at half the speed.
        let pages = m.partition.changed(at + first as u64 * 4096, last - first + 1).unwrap_or_else(|| { std::thread::sleep(Duration::from_millis(16)); vec![u64::MAX; (last - first) / 64 + 1] });
        self.frames.mark(first, &pages)
    }

    fn show(&self, r: &[u16; 11]) {
        let line = r[LINE].max(r[WIDTH]) as usize;
        let size = Size { w: r[WIDTH] as usize, h: r[HEIGHT] as usize, line, start: (r[Y] as usize * line + r[X] as usize) * 4 };
        let size = if r[ENABLE] & 1 != 0 && r[DEPTH] == 32 && size.bytes().is_some() { size } else { Size::default() };
        if !self.left.load(SeqCst) && size != self.frames.size() { self.frames.set_size(size); }
    }
}

impl Device for Screen {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        match offset {
            0..=0x7f => get(&self.edid, offset, size),
            0x500..=0x515 => self.registers.lock().unwrap()[(offset as usize - 0x500) / 2] as u64,
            _ => 0,
        }
    }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        if !(0x502..=0x513).contains(&offset) || size != 2 { return; }
        let mut r = self.registers.lock().unwrap();
        let i = (offset as usize - 0x500) / 2;
        r[i] = value as u16;
        if i == ENABLE && value & 1 != 0 { (r[LINE], r[X], r[Y]) = (r[WIDTH], 0, 0); }
        self.show(&r);
    }
}

/// A monitor's description of itself, with this size as its own.
fn edid((w, h): (u16, u16)) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[..20].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0x4a, 0x4d, 1, 0, 1, 0, 0, 0, 1, 30, 1, 4]);   // made by "RRM", 2020, version 1.4
    e[20..25].copy_from_slice(&[0xa5, 52, 29, 120, 0x06]);   // digital, 8 bits, 52 x 29 cm, gamma 2.2, sRGB
    e[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    e[38..54].fill(1);
    // The one timing: 60 pictures a second, with small margins.
    let (blank_x, blank_y) = (160u32, 30u32);
    let clock = (w as u32 + blank_x) * (h as u32 + blank_y) * 60 / 10_000;
    let d = &mut e[54..72];
    put(d, 0, 2, clock.min(0xffff) as u64);
    let (w, h) = (w as u32, h as u32);
    d[2..12].copy_from_slice(&[w as u8, blank_x as u8, (w >> 8 << 4 | blank_x >> 8) as u8, h as u8, blank_y as u8, (h >> 8 << 4 | blank_y >> 8) as u8, 48, 32, 3 << 4 | 5, 0]);
    d[12..18].copy_from_slice(&[8, 35, 2 << 4 | 1, 0, 0, 0x1e]);
    e[75] = 0xfc;
    e[77..90].copy_from_slice(b"RWSM\n        ");
    e[93] = 0x10;
    e[111] = 0x10;
    e[127] = 0u8.wrapping_sub(e.iter().fold(0, |s, b| s.wrapping_add(*b)));
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_room_for_the_gpus_picture() {
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (1366, 768)] {
            let s = Screen::place(w, h).unwrap();
            assert!(s.start % 4096 == 0 && s.start + s.bytes().unwrap() <= frames::MEMORY && s.line == w, "{w} x {h}");
        }
        // The plain screen's picture, at the start, stays whole.
        assert!(Screen::place(2560, 1440).unwrap().start > 2560 * 1440 * 4);
        assert_eq!([Screen::place(8192, 8192), Screen::place(usize::MAX, 2)], [None; 2]);
    }
}
