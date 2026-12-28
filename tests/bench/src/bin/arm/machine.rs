//! The test machine: memory, the processor's state, and the interpreter.
use crate::isa::*;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering::SeqCst};
use windows_sys::Win32::System::Memory::*;

pub const RAM: u64 = 0x4000_0000;
pub const RAM_SIZE: u64 = 512 << 20;
/// macOS's page size on ARM.
pub const PAGE_BITS: u32 = 14;
pub const TLB: usize = 1024;
pub const JUMPS: usize = 4096;

/// A page the program has used: `tag` is its address, `add` leads from a guest address to this process's.
#[repr(C)] #[derive(Clone, Copy)] pub struct Page { pub tag: u64, pub add: u64 }
#[repr(C)] #[derive(Clone, Copy)] pub struct Jump { pub pc: u64, pub code: u64 }

/// What compiled code reads and writes. A register holds the address.
#[repr(C)]
pub struct State {
    pub x: [u64; 32],
    pub q: [[u64; 2]; 32],
    pub flags: [u64; 4],
    pub reserved: [u64; 2],
    pub pc: u64,
    /// Set by another thread to get the processor's attention: checked in every loop.
    pub attention: u64,
    pub fault: u64,
    pub slow: [u64; 2],
    /// The exit that compiled code left through, to be joined to the code that follows.
    pub exit: u64,
    pub read: [Page; TLB],
    pub write: [Page; TLB],
    pub jumps: [Jump; JUMPS],
}

pub struct Machine { pub s: Box<State>, pub ram: *mut u8, pub misses: u64, start: std::time::Instant }

impl Machine {
    pub fn new() -> Machine {
        unsafe {
            // From address 0 on, so that a mode without checks can add one number to every address.
            let all = VirtualAlloc(std::ptr::null(), (RAM + RAM_SIZE) as usize, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!all.is_null());
            let ram = all.add(RAM as usize);
            assert!(!VirtualAlloc(ram.cast(), RAM_SIZE as usize, MEM_COMMIT, PAGE_READWRITE).is_null());
            assert!(!VirtualAlloc(all.add(0x0900_0000).cast(), 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());   // the serial port, ignored
            let mut s: Box<State> = Box::from_raw(std::alloc::alloc_zeroed(std::alloc::Layout::new::<State>()).cast());
            s.read.fill(Page { tag: !0, add: 0 });
            s.write.fill(Page { tag: !0, add: 0 });
            s.jumps.fill(Jump { pc: !0, code: 0 });
            Machine { s, ram, misses: 0, start: std::time::Instant::now() }
        }
    }

    /// What added to a guest address gives this process's.
    pub fn base(&self) -> u64 { (self.ram as u64).wrapping_sub(RAM) }

    /// A page not in the table: found and noted. A real one reads up to three levels of page tables here.
    pub fn miss(&mut self, at: u64, write: bool) -> Option<u64> {
        self.misses += 1;
        let page = at >> PAGE_BITS << PAGE_BITS;
        if !(RAM..RAM + RAM_SIZE).contains(&at) { return if page == 0x0900_0000 { Some(self.base()) } else { None }; }
        let entry = Page { tag: page, add: self.base() };
        let i = (at >> PAGE_BITS) as usize % TLB;
        if write { self.s.write[i] = entry; } else { self.s.read[i] = entry; }
        Some(entry.add)
    }

    fn host(&mut self, at: u64, bytes: u32, write: bool) -> *mut u8 {
        let page = if write { &self.s.write } else { &self.s.read }[(at >> PAGE_BITS) as usize % TLB];
        let add = if (at + bytes as u64 - 1) >> PAGE_BITS << PAGE_BITS == page.tag { page.add } else {
            self.miss(at, write).unwrap_or_else(|| panic!("no memory at {at:#x}, pc {:#x}", self.s.pc))
        };
        at.wrapping_add(add) as *mut u8
    }

    pub fn word(&self, pc: u64) -> u32 { Code(self.ram).word(pc) }
}

/// The program's code, for compilers on other threads.
#[derive(Clone, Copy)] pub struct Code(pub *mut u8);
unsafe impl Send for Code {}
impl Code {
    pub fn word(self, pc: u64) -> u32 {
        assert!((RAM..RAM + RAM_SIZE).contains(&pc), "no code at {pc:#x}");
        unsafe { self.0.add((pc - RAM) as usize).cast::<u32>().read() }
    }
}

pub fn clock(m: &Machine) -> u64 { m.start.elapsed().as_nanos() as u64 }

macro_rules! by_size {
    ($bytes:expr, $p:expr, |$a:ident: $t:ident| $body:expr) => { match $bytes {
        1 => { type $t = u8; let $a = &*$p.cast::<AtomicU8>(); $body }
        2 => { type $t = u16; let $a = &*$p.cast::<AtomicU16>(); $body }
        4 => { type $t = u32; let $a = &*$p.cast::<AtomicU32>(); $body }
        _ => { type $t = u64; let $a = &*$p.cast::<AtomicU64>(); $body }
    } };
}

fn float(double: bool, v: u64) -> f64 { if double { f64::from_bits(v) } else { f32::from_bits(v as u32) as f64 } }
fn bits(double: bool, v: f64) -> u64 { if double { v.to_bits() } else { (v as f32).to_bits() as u64 } }

impl Cpu for Machine {
    type V = u64;
    type Q = [u64; 2];
    #[inline(always)] fn imm(&mut self, n: u64) -> u64 { n }
    #[inline(always)] fn get(&mut self, n: u32) -> u64 { self.s.x[n as usize & 31] }
    #[inline(always)] fn set(&mut self, n: u32, v: u64) { self.s.x[n as usize & 31] = v; }
    fn getq(&mut self, n: u32) -> [u64; 2] { self.s.q[n as usize] }
    fn setq(&mut self, n: u32, v: [u64; 2]) { self.s.q[n as usize] = v; }
    #[inline(always)]
    fn int(&mut self, op: Int, a: u64, b: u64) -> u64 {
        match op {
            Int::Add => a.wrapping_add(b),
            Int::Sub => a.wrapping_sub(b),
            Int::And => a & b,
            Int::Or => a | b,
            Int::Xor => a ^ b,
            Int::Mul => a.wrapping_mul(b),
            Int::UMulHi => (a as u128 * b as u128 >> 64) as u64,
            Int::SMulHi => (a as i64 as i128 * b as i64 as i128 >> 64) as u64,
            Int::UDiv => a.checked_div(b).unwrap_or(0),
            Int::SDiv => if b == 0 { 0 } else { (a as i64).wrapping_div(b as i64) as u64 },
            Int::Shl => a << (b & 63),
            Int::Shr => a >> (b & 63),
            Int::Sar => (a as i64 >> (b & 63)) as u64,
            Int::Ror => a.rotate_right(b as u32 & 63),
        }
    }
    #[inline(always)] fn is(&mut self, op: Is, a: u64, b: u64) -> u64 { (match op { Is::Eq => a == b, Is::Below => a < b }) as u64 }
    #[inline(always)] fn select(&mut self, c: u64, a: u64, b: u64) -> u64 { if c != 0 { a } else { b } }
    #[inline(always)] fn extend(&mut self, v: u64, bits: u32, signed: bool) -> u64 { let n = 64 - bits; if signed { ((v << n) as i64 >> n) as u64 } else { v << n >> n } }
    fn clz(&mut self, v: u64) -> u64 { v.leading_zeros() as u64 }
    fn reverse_bits(&mut self, v: u64) -> u64 { v.reverse_bits() }
    fn reverse_bytes(&mut self, v: u64) -> u64 { v.swap_bytes() }
    fn load(&mut self, at: u64, bytes: u32) -> u64 {
        let p = self.host(at, bytes, false);
        unsafe { match bytes { 1 => p.read() as u64, 2 => p.cast::<u16>().read_unaligned() as u64, 4 => p.cast::<u32>().read_unaligned() as u64, _ => p.cast::<u64>().read_unaligned() } }
    }
    fn store(&mut self, at: u64, bytes: u32, v: u64) {
        let p = self.host(at, bytes, true);
        unsafe { match bytes { 1 => p.write(v as u8), 2 => p.cast::<u16>().write_unaligned(v as u16), 4 => p.cast::<u32>().write_unaligned(v as u32), _ => p.cast::<u64>().write_unaligned(v) } }
    }
    fn loadq(&mut self, at: u64) -> [u64; 2] { let p = self.host(at, 16, false); unsafe { p.cast::<[u64; 2]>().read_unaligned() } }
    fn storeq(&mut self, at: u64, v: [u64; 2]) { let p = self.host(at, 16, true); unsafe { p.cast::<[u64; 2]>().write_unaligned(v) } }
    fn swap(&mut self, op: Swap, at: u64, bytes: u32, v: u64) -> u64 {
        let p = self.host(at, bytes, true);
        unsafe { by_size!(bytes, p, |a: T| (match op {
            Swap::Add => a.fetch_add(v as T, SeqCst),
            Swap::Clear => a.fetch_and(!(v as T), SeqCst),
            Swap::Xor => a.fetch_xor(v as T, SeqCst),
            Swap::Set => a.fetch_or(v as T, SeqCst),
            Swap::Swap => a.swap(v as T, SeqCst),
        }) as u64) }
    }
    fn compare_swap(&mut self, at: u64, bytes: u32, old: u64, new: u64) -> u64 {
        let p = self.host(at, bytes, true);
        unsafe { by_size!(bytes, p, |a: T| a.compare_exchange(old as T, new as T, SeqCst, SeqCst).unwrap_or_else(|seen| seen) as u64) }
    }
    fn reserve(&mut self, at: u64, v: u64) { self.s.reserved = [at, v]; }
    fn reserved(&mut self) -> (u64, u64) { (self.s.reserved[0], self.s.reserved[1]) }
    fn flags(&mut self) -> [u64; 4] { self.s.flags }
    fn set_flags(&mut self, f: [u64; 4]) { self.s.flags = f; }
    fn q(&mut self, low: u64, high: u64) -> [u64; 2] { [low, high] }
    fn low(&mut self, q: [u64; 2]) -> u64 { q[0] }
    fn high(&mut self, q: [u64; 2]) -> u64 { q[1] }
    fn float(&mut self, op: Float, double: bool, a: [u64; 2], b: [u64; 2]) -> [u64; 2] {
        // f32 results are the same when worked out in f64 and rounded once, for these operations.
        let top = if double { 1 << 63 } else { 1u64 << 31 };
        let v = match op { Float::Neg => a[0] ^ top, Float::Abs => a[0] & !top, _ => {
            let (a, b) = (float(double, a[0]), float(double, b[0]));
            bits(double, match op { Float::Add => a + b, Float::Sub => a - b, Float::Mul => a * b, Float::Div => a / b, _ => a.sqrt() })
        } };
        [if double { v } else { v as u32 as u64 }, 0]
    }
    fn fma(&mut self, double: bool, a: [u64; 2], b: [u64; 2], c: [u64; 2]) -> [u64; 2] {
        let f = |v: [u64; 2]| f32::from_bits(v[0] as u32);
        [if double { f64::from_bits(a[0]).mul_add(f64::from_bits(b[0]), f64::from_bits(c[0])).to_bits() } else { f(a).mul_add(f(b), f(c)).to_bits() as u64 }, 0]
    }
    fn float_compare(&mut self, double: bool, a: [u64; 2], b: [u64; 2]) -> [u64; 3] {
        let (a, b) = (float(double, a[0]), float(double, b[0]));
        [(a < b) as u64, (a == b) as u64, (a.is_nan() || b.is_nan()) as u64]
    }
    fn from_int(&mut self, double: bool, v: u64, signed: bool) -> [u64; 2] {
        [match (double, signed) { (true, true) => (v as i64 as f64).to_bits(), (true, false) => (v as f64).to_bits(), (false, true) => (v as i64 as f32).to_bits() as u64, (false, false) => (v as f32).to_bits() as u64 }, 0]
    }
    fn to_int(&mut self, double: bool, q: [u64; 2], signed: bool, wide: bool) -> u64 {
        let v = float(double, q[0]);
        match (signed, wide) { (true, true) => v as i64 as u64, (false, true) => v as u64, (true, false) => v as i32 as u32 as u64, (false, false) => v as u32 as u64 }
    }
    fn convert(&mut self, to_double: bool, q: [u64; 2]) -> [u64; 2] { [bits(to_double, float(!to_double, q[0])), 0] }
    fn clock(&mut self) -> u64 { clock(self) }
}

/// Carries out one instruction. False: the program asked to stop.
#[inline(always)]
pub fn interpret(m: &mut Machine) -> (bool, bool) {
    let pc = m.s.pc;
    let w = m.word(pc);
    let (next, jumped) = match step(m, w, pc) {
        Flow::Next => (pc + 4, false),
        Flow::Jump(to) | Flow::Call(to) => (to, true),
        Flow::Branch(taken, to) => (if taken != 0 { to } else { pc + 4 }, true),
        Flow::Indirect(to) => (to, true),
        Flow::Off => return (false, true),
        Flow::Unknown => panic!("unknown instruction {w:08x} at {pc:#x}"),
    };
    m.s.pc = next;
    (true, jumped)
}
