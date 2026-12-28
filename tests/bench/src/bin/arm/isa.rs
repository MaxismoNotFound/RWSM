//! What ARM's instructions do, written once for whoever carries them out: the interpreter works on numbers, the
//! compiler on the values of the code it is building. Only what the test programs contain.

/// Where a program goes after an instruction.
pub enum Flow<V> {
    Next,
    Jump(u64),
    /// A call: like a jump, but what follows it is another piece of code.
    Call(u64),
    Branch(V, u64),
    Indirect(V),
    /// The program asks the machine to stop.
    Off,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Int { Add, Sub, And, Or, Xor, Mul, UMulHi, SMulHi, UDiv, SDiv, Shl, Shr, Sar, Ror }
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Is { Eq, Below }
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Float { Add, Sub, Mul, Div, Sqrt, Neg, Abs }
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Swap { Add, Clear, Xor, Set, Swap }

/// `V` is a 64-bit number, `Q` a 128-bit register.
pub trait Cpu {
    type V: Copy;
    type Q: Copy;
    fn imm(&mut self, n: u64) -> Self::V;
    /// Register 31 is the stack pointer here.
    fn get(&mut self, n: u32) -> Self::V;
    fn set(&mut self, n: u32, v: Self::V);
    fn getq(&mut self, n: u32) -> Self::Q;
    fn setq(&mut self, n: u32, v: Self::Q);
    fn int(&mut self, op: Int, a: Self::V, b: Self::V) -> Self::V;
    /// 1 or 0.
    fn is(&mut self, op: Is, a: Self::V, b: Self::V) -> Self::V;
    fn select(&mut self, c: Self::V, a: Self::V, b: Self::V) -> Self::V;
    fn extend(&mut self, v: Self::V, bits: u32, signed: bool) -> Self::V;
    fn clz(&mut self, v: Self::V) -> Self::V;
    fn reverse_bits(&mut self, v: Self::V) -> Self::V;
    fn reverse_bytes(&mut self, v: Self::V) -> Self::V;
    fn load(&mut self, at: Self::V, bytes: u32) -> Self::V;
    fn store(&mut self, at: Self::V, bytes: u32, v: Self::V);
    fn loadq(&mut self, at: Self::V) -> Self::Q;
    fn storeq(&mut self, at: Self::V, v: Self::Q);
    /// The lowest part of a 128-bit register; loading clears the rest.
    fn load_float(&mut self, at: Self::V, bytes: u32) -> Self::Q { let (v, z) = (self.load(at, bytes), self.imm(0)); self.q(v, z) }
    fn store_float(&mut self, at: Self::V, bytes: u32, q: Self::Q) { let v = self.low(q); self.store(at, bytes, v); }
    /// The next two accesses are to these neighbours, `bytes` each: one check does for both.
    fn neighbours(&mut self, _at: Self::V, _second: Self::V, _bytes: u32, _write: bool) {}
    /// Atomic; gives the old value.
    fn swap(&mut self, op: Swap, at: Self::V, bytes: u32, v: Self::V) -> Self::V;
    fn compare_swap(&mut self, at: Self::V, bytes: u32, old: Self::V, new: Self::V) -> Self::V;
    /// Where and what the last exclusive load read.
    fn reserve(&mut self, at: Self::V, v: Self::V);
    fn reserved(&mut self) -> (Self::V, Self::V);
    /// N, Z, C, V, each 1 or 0.
    fn flags(&mut self) -> [Self::V; 4];
    fn set_flags(&mut self, f: [Self::V; 4]);
    fn q(&mut self, low: Self::V, high: Self::V) -> Self::Q;
    fn low(&mut self, q: Self::Q) -> Self::V;
    fn high(&mut self, q: Self::Q) -> Self::V;
    /// One f64, or f32, in the lowest part; the rest of the result is 0.
    fn float(&mut self, op: Float, double: bool, a: Self::Q, b: Self::Q) -> Self::Q;
    /// a * b + c, rounded once.
    fn fma(&mut self, double: bool, a: Self::Q, b: Self::Q, c: Self::Q) -> Self::Q;
    /// Less, equal, unordered.
    fn float_compare(&mut self, double: bool, a: Self::Q, b: Self::Q) -> [Self::V; 3];
    fn from_int(&mut self, double: bool, v: Self::V, signed: bool) -> Self::Q;
    fn to_int(&mut self, double: bool, q: Self::Q, signed: bool, wide: bool) -> Self::V;
    fn convert(&mut self, to_double: bool, q: Self::Q) -> Self::Q;
    fn clock(&mut self) -> Self::V;

    /// The flags of a - b. The compiler also remembers a and b for the branch that follows.
    fn compare(&mut self, wide: bool, a: Self::V, b: Self::V) { let f = sub_flags(self, wide, a, b); self.set_flags(f); }
    fn condition(&mut self, c: u32) -> Self::V { let f = self.flags(); condition(self, c, f) }
}

pub const CLOCK_HZ: u64 = 1_000_000_000;

fn bits(w: u32, at: u32, n: u32) -> u32 { w >> at & ((1 << n) - 1) }
fn signed(v: u32, n: u32) -> u64 { ((v << (32 - n)) as i32 >> (32 - n)) as i64 as u64 }

fn narrow<C: Cpu + ?Sized>(c: &mut C, wide: bool, v: C::V) -> C::V { if wide { v } else { c.extend(v, 32, false) } }
fn sign<C: Cpu + ?Sized>(c: &mut C, wide: bool, v: C::V) -> C::V {
    let n = c.imm(if wide { 63 } else { 31 });
    let v = c.int(Int::Shr, v, n);
    if wide { v } else { let one = c.imm(1); c.int(Int::And, v, one) }
}

pub fn sub_flags<C: Cpu + ?Sized>(c: &mut C, wide: bool, a: C::V, b: C::V) -> [C::V; 4] {
    let r = c.int(Int::Sub, a, b);
    let r = narrow(c, wide, r);
    let (zero, one) = (c.imm(0), c.imm(1));
    let borrow = c.is(Is::Below, a, b);
    let (ab, ar) = (c.int(Int::Xor, a, b), c.int(Int::Xor, a, r));
    let v = c.int(Int::And, ab, ar);
    [sign(c, wide, r), c.is(Is::Eq, r, zero), c.int(Int::Xor, borrow, one), sign(c, wide, v)]
}

fn add_flags<C: Cpu>(c: &mut C, wide: bool, a: C::V, b: C::V, r: C::V) -> [C::V; 4] {
    let zero = c.imm(0);
    let (ar, br) = (c.int(Int::Xor, a, r), c.int(Int::Xor, b, r));
    let v = c.int(Int::And, ar, br);
    [sign(c, wide, r), c.is(Is::Eq, r, zero), c.is(Is::Below, r, a), sign(c, wide, v)]
}

pub fn condition<C: Cpu + ?Sized>(c: &mut C, cond: u32, [n, z, cy, v]: [C::V; 4]) -> C::V {
    let one = c.imm(1);
    let not = |c: &mut C, x| c.int(Int::Xor, x, one);
    let r = match cond >> 1 {
        0 => z,
        1 => cy,
        2 => n,
        3 => v,
        4 => { let nz = not(c, z); c.int(Int::And, cy, nz) }
        5 => { let nv = c.int(Int::Xor, n, v); not(c, nv) }
        6 => { let nv = c.int(Int::Xor, n, v); let bad = c.int(Int::Or, nv, z); not(c, bad) }
        _ => return one,
    };
    if cond & 1 == 1 { not(c, r) } else { r }
}

/// ARM's packed form of repeating bit patterns.
pub fn bitmask(n: u32, immr: u32, imms: u32) -> Option<u64> {
    let len = 31 - (n << 6 | (!imms & 0x3f)).leading_zeros().min(31);
    if n << 6 | (!imms & 0x3f) == 0 || len == 0 { return None; }
    let size = 1u32 << len;
    let (s, r) = (imms & (size - 1), immr & (size - 1));
    if s == size - 1 { return None; }
    let ones = u64::MAX >> (63 - s);
    let mask = if size == 64 { u64::MAX } else { (1 << size) - 1 };
    let mut e = if r == 0 { ones } else { (ones >> r | ones << (size - r)) & mask };
    let mut width = size;
    while width < 64 { e |= e << width; width *= 2; }
    Some(e)
}

/// Pointer signing with a mixer of our own: the program only sees that signing and checking agree.
fn signature<C: Cpu>(c: &mut C, p: C::V, context: C::V, key: u64) -> C::V {
    let (k, rot, m, top) = (c.imm(key), c.imm(23), c.imm(0x9e37_79b9_7f4a_7c15), c.imm(0xff7f_0000_0000_0000));
    let x = c.int(Int::Ror, context, rot);
    let x = c.int(Int::Xor, x, p);
    let x = c.int(Int::Xor, x, k);
    let x = c.int(Int::Mul, x, m);
    c.int(Int::And, x, top)
}
const KEYS: [u64; 4] = [0x1357_9bdf_0246_8ace, 0x0f1e_2d3c_4b5a_6978, 0xa5a5_1234_5a5a_4321, 0x0246_1357_8ace_9bdf];

fn plain<C: Cpu>(c: &mut C, p: C::V) -> C::V { c.extend(p, 48, true) }
fn pac<C: Cpu>(c: &mut C, p: C::V, context: C::V, key: usize) -> C::V {
    let p = plain(c, p);
    let s = signature(c, p, context, KEYS[key]);
    c.int(Int::Xor, p, s)
}
/// The pointer without its signature; one that can't be used when it doesn't fit.
fn aut<C: Cpu>(c: &mut C, p: C::V, context: C::V, key: usize) -> C::V {
    let real = plain(c, p);
    let again = pac(c, real, context, key);
    let ok = c.is(Is::Eq, again, p);
    let bad = c.imm(0x2000_0000_0000_0000);
    let bad = c.int(Int::Xor, real, bad);
    c.select(ok, real, bad)
}

fn gpr<C: Cpu>(c: &mut C, n: u32) -> C::V { if n == 31 { c.imm(0) } else { c.get(n) } }
fn set<C: Cpu>(c: &mut C, wide: bool, n: u32, v: C::V) { if n != 31 { let v = narrow(c, wide, v); c.set(n, v); } }

fn shifted<C: Cpu>(c: &mut C, wide: bool, v: C::V, kind: u32, by: C::V) -> C::V {
    match (kind, wide) {
        (0, _) => c.int(Int::Shl, v, by),
        (1, _) => { let v = narrow(c, wide, v); c.int(Int::Shr, v, by) }
        (2, true) => c.int(Int::Sar, v, by),
        (2, false) => { let v = c.extend(v, 32, true); c.int(Int::Sar, v, by) }
        (_, true) => c.int(Int::Ror, v, by),
        (_, false) => {   // both halves hold the number, so a 64-bit rotation gives the right low half
            let n = c.imm(32);
            let v = c.extend(v, 32, false);
            let h = c.int(Int::Shl, v, n);
            let v = c.int(Int::Or, v, h);
            c.int(Int::Ror, v, by)
        }
    }
}

fn extended<C: Cpu>(c: &mut C, v: C::V, option: u32, shift: u32) -> C::V {
    let v = c.extend(v, 8 << (option & 3), option & 4 != 0);
    if shift == 0 { v } else { let n = c.imm(shift as u64); c.int(Int::Shl, v, n) }
}

/// Add or subtract, with flags when asked; `b` is as wide as the operation.
fn add_sub<C: Cpu>(c: &mut C, wide: bool, sub: bool, flags: bool, a: C::V, b: C::V) -> C::V {
    if !flags { let r = c.int(if sub { Int::Sub } else { Int::Add }, a, b); return narrow(c, wide, r); }
    let (a, b) = (narrow(c, wide, a), narrow(c, wide, b));
    let r = c.int(if sub { Int::Sub } else { Int::Add }, a, b);
    let r = narrow(c, wide, r);
    if sub { c.compare(wide, a, b); } else { let f = add_flags(c, wide, a, b, r); c.set_flags(f); }
    r
}

fn logic<C: Cpu>(c: &mut C, wide: bool, opc: u32, a: C::V, b: C::V) -> C::V {
    let r = c.int([Int::And, Int::Or, Int::Xor, Int::And][opc as usize], a, b);
    let r = narrow(c, wide, r);
    if opc == 3 { let zero = c.imm(0); let f = [sign(c, wide, r), c.is(Is::Eq, r, zero), zero, zero]; c.set_flags(f); }
    r
}

/// A new value for one element, by size and kind: the usual loads and stores.
fn load_store<C: Cpu>(c: &mut C, w: u32, at: C::V) -> bool {
    let (size, vector, opc, t) = (bits(w, 30, 2), bits(w, 26, 1), bits(w, 22, 2), bits(w, 0, 5));
    if vector == 1 {
        match (size, opc) {
            (0, 2) => { let q = c.getq(t); c.storeq(at, q); }
            (0, 3) => { let q = c.loadq(at); c.setq(t, q); }
            (_, 0) => { let q = c.getq(t); c.store_float(at, 1 << size, q); }
            (_, 1) => { let q = c.load_float(at, 1 << size); c.setq(t, q); }
            _ => return false,
        }
        return true;
    }
    match opc {
        0 => { let v = gpr(c, t); c.store(at, 1 << size, v); }
        1 => { let v = c.load(at, 1 << size); set(c, true, t, v); }
        2 if size == 3 => {}   // prefetch
        _ => { let v = c.load(at, 1 << size); let v = c.extend(v, 8 << size, true); set(c, opc == 2, t, v); }
    }
    true
}

pub fn step<C: Cpu>(c: &mut C, w: u32, pc: u64) -> Flow<C::V> {
    let (d, n, m) = (bits(w, 0, 5), bits(w, 5, 5), bits(w, 16, 5));
    let wide = w >> 31 == 1;
    let known = match bits(w, 25, 4) {
        8 | 9 => immediate(c, w, pc, d, n, wide),
        10 | 11 => return branch(c, w, pc),
        4 | 6 | 12 | 14 => memory(c, w, pc, d, n, m),
        5 | 13 => register(c, w, d, n, m, wide),
        7 | 15 => floating(c, w, d, n, m),
        _ => false,
    };
    if known { Flow::Next } else { Flow::Unknown }
}

fn immediate<C: Cpu>(c: &mut C, w: u32, pc: u64, d: u32, n: u32, wide: bool) -> bool {
    let opc = bits(w, 29, 2);
    match bits(w, 23, 3) {
        0 | 1 => {   // adr, adrp
            let by = signed(bits(w, 5, 19) << 2 | opc, 21);
            let v = c.imm(if wide { (pc & !0xfff).wrapping_add(by << 12) } else { pc.wrapping_add(by) });
            set(c, true, d, v);
        }
        2 => {   // add, sub
            let (a, b) = (c.get(n), c.imm((bits(w, 10, 12) as u64) << (12 * bits(w, 22, 1))));
            let r = add_sub(c, wide, opc & 2 != 0, opc & 1 != 0, a, b);
            if opc & 1 != 0 { set(c, wide, d, r); } else { c.set(d, r); }
        }
        4 => {   // and, orr, eor, ands
            let Some(mask) = bitmask(bits(w, 22, 1), bits(w, 16, 6), bits(w, 10, 6)) else { return false };
            let (a, b) = (gpr(c, n), c.imm(if wide { mask } else { mask & 0xffff_ffff }));
            let r = logic(c, wide, opc, a, b);
            if opc == 3 { set(c, wide, d, r); } else { c.set(d, r); }
        }
        5 => {   // movn, movz, movk
            let (v, at) = (bits(w, 5, 16) as u64, 16 * bits(w, 21, 2));
            match opc {
                0 => { let v = c.imm(!(v << at)); set(c, wide, d, v); }
                2 => { let v = c.imm(v << at); set(c, wide, d, v); }
                3 => {
                    let (old, keep, v) = (gpr(c, d), c.imm(!(0xffff << at)), c.imm(v << at));
                    let r = c.int(Int::And, old, keep);
                    let r = c.int(Int::Or, r, v);
                    set(c, wide, d, r);
                }
                _ => return false,
            }
        }
        6 => {   // sbfm, bfm, ubfm
            let (r, s, size) = (bits(w, 16, 6), bits(w, 10, 6), if wide { 64 } else { 32 });
            let a = gpr(c, n);
            // The field's length, and where it goes: down to bit 0, or up from it.
            let (length, from, to) = if s >= r { (s - r + 1, r, 0) } else { (s + 1, 0, size - r) };
            let (from, to_v) = (c.imm(from as u64), c.imm(to as u64));
            let a = narrow(c, wide, a);
            if opc == 0 && s == size - 1 {   // asr
                let a = c.extend(a, size, true);
                let v = c.int(Int::Sar, a, from);
                set(c, wide, d, v);
                return true;
            }
            let v = c.int(Int::Shr, a, from);
            match opc {
                2 if s == size - 1 => set(c, wide, d, v),   // lsr
                0 | 2 => {
                    let v = if length == 64 { v } else { c.extend(v, length, opc == 0) };
                    let v = c.int(Int::Shl, v, to_v);
                    set(c, wide, d, v);
                }
                1 => {
                    let mask = u64::MAX >> (64 - length) << to;
                    let (old, keep, mask) = (gpr(c, d), c.imm(!mask), c.imm(mask));
                    let v = c.int(Int::Shl, v, to_v);
                    let v = c.int(Int::And, v, mask);
                    let old = c.int(Int::And, old, keep);
                    let v = c.int(Int::Or, v, old);
                    set(c, wide, d, v);
                }
                _ => return false,
            }
        }
        7 => {   // extr
            let (hi, lo, by) = (gpr(c, n), gpr(c, bits(w, 16, 5)), bits(w, 10, 6));
            let size = if wide { 64 } else { 32 };
            let lo = narrow(c, wide, lo);
            if by == 0 { set(c, wide, d, lo); return true; }
            let (down, up) = (c.imm(by as u64), c.imm((size - by) as u64));
            let r = if bits(w, 16, 5) == n && wide { c.int(Int::Ror, lo, down) } else {
                let (lo, hi) = (c.int(Int::Shr, lo, down), c.int(Int::Shl, hi, up));
                c.int(Int::Or, lo, hi)
            };
            set(c, wide, d, r);
        }
        _ => return false,
    }
    true
}

fn branch<C: Cpu>(c: &mut C, w: u32, pc: u64) -> Flow<C::V> {
    let to = |field: u32, n: u32| pc.wrapping_add(signed(field, n) << 2);
    let (t, wide) = (bits(w, 0, 5), w >> 31 == 1);
    let zero = c.imm(0);
    match w >> 24 {
        0x14..=0x17 => return Flow::Jump(to(bits(w, 0, 26), 26)),
        0x94..=0x97 => { let next = c.imm(pc + 4); c.set(30, next); return Flow::Call(to(bits(w, 0, 26), 26)); }
        0x54 => { let v = c.condition(bits(w, 0, 4)); return Flow::Branch(v, to(bits(w, 5, 19), 19)); }
        0x34 | 0x35 | 0xb4 | 0xb5 => {
            let v = gpr(c, t);
            let v = narrow(c, wide, v);
            let v = c.is(Is::Eq, v, zero);
            let one = c.imm(1);
            return Flow::Branch(if w >> 24 & 1 == 1 { c.int(Int::Xor, v, one) } else { v }, to(bits(w, 5, 19), 19));
        }
        0x36 | 0x37 | 0xb6 | 0xb7 => {
            let (v, bit) = (gpr(c, t), c.imm(1 << (bits(w, 31, 1) << 5 | bits(w, 19, 5))));
            let v = c.int(Int::And, v, bit);
            let v = c.is(Is::Eq, v, zero);
            let one = c.imm(1);
            return Flow::Branch(if w >> 24 & 1 == 1 { c.int(Int::Xor, v, one) } else { v }, to(bits(w, 5, 14), 14));
        }
        _ => {}
    }
    if w >> 25 == 0x6b {   // br, blr, ret and their signed forms
        let (opc, signed_form, key, n) = (bits(w, 21, 4), bits(w, 11, 1), bits(w, 10, 1) as usize, bits(w, 5, 5));
        let mut v = gpr(c, if signed_form == 1 && opc == 2 { 30 } else { n });
        if signed_form == 1 {
            let context = if opc & 8 != 0 { c.get(t) } else if opc == 2 { c.get(31) } else { zero };
            v = aut(c, v, context, key);
        }
        if opc & 7 == 1 { let next = c.imm(pc + 4); c.set(30, next); }
        return if opc & 7 <= 2 { Flow::Indirect(v) } else { Flow::Unknown };
    }
    if w & 0xffe0_001f == 0xd400_0002 { return Flow::Off; }   // hvc
    if w & 0xffff_f01f == 0xd503_201f {   // hints, some of them pointer signing with fixed registers
        let hint = bits(w, 5, 7);
        let (sign, key, context) = match hint {
            25 | 27 => (true, (hint == 27) as usize, 31),
            29 | 31 => (false, (hint == 31) as usize, 31),
            24 | 26 => (true, (hint == 26) as usize, 32),
            28 | 30 => (false, (hint == 30) as usize, 32),
            _ => return Flow::Next,
        };
        let (p, context) = (c.get(30), if context == 32 { zero } else { c.get(context) });
        let p = if sign { pac(c, p, context, key) } else { aut(c, p, context, key) };
        c.set(30, p);
        return Flow::Next;
    }
    if w & 0xffff_f000 == 0xd503_3000 { return Flow::Next; }   // barriers: x86 keeps this order itself, except store to load
    if w & 0xffd0_0000 == 0xd510_0000 || w & 0xfff0_0000 == 0xd530_0000 || w & 0xfff8_0000 == 0xd508_0000 {   // system registers
        if bits(w, 21, 1) == 1 {
            let v = match bits(w, 5, 15) {
                0x5f02 | 0x5f01 => c.clock(),   // cntvct, cntpct
                0x5f00 => c.imm(CLOCK_HZ),
                _ => zero,
            };
            set(c, true, t, v);
        }
        return Flow::Next;   // the test machine has nothing to set up
    }
    Flow::Unknown
}

fn memory<C: Cpu>(c: &mut C, w: u32, pc: u64, t: u32, n: u32, m: u32) -> bool {
    let size = bits(w, 30, 2);
    let vector = bits(w, 26, 1) == 1;
    match bits(w, 27, 3) {
        5 => {   // pairs
            let (mode, load, t2) = (bits(w, 23, 2), bits(w, 22, 1) == 1, bits(w, 10, 5));
            let bytes = if vector { 4 << size } else { 4 << (size >> 1) };
            let by = c.imm(signed(bits(w, 15, 7), 7).wrapping_mul(bytes as u64));
            let base = c.get(n);
            let moved = c.int(Int::Add, base, by);
            let at = if mode == 1 { base } else { moved };
            let step = c.imm(bytes as u64);
            let second = c.int(Int::Add, at, step);
            c.neighbours(at, second, bytes, !load);
            match (vector, load) {
                (true, true) if bytes == 16 => { let (a, b) = (c.loadq(at), c.loadq(second)); c.setq(t, a); c.setq(t2, b); }
                (true, false) if bytes == 16 => { let (a, b) = (c.getq(t), c.getq(t2)); c.storeq(at, a); c.storeq(second, b); }
                (true, true) => {
                    let (a, b) = (c.load_float(at, bytes), c.load_float(second, bytes));
                    c.setq(t, a);
                    c.setq(t2, b);
                }
                (true, false) => {
                    let (a, b) = (c.getq(t), c.getq(t2));
                    c.store_float(at, bytes, a);
                    c.store_float(second, bytes, b);
                }
                (false, true) => {
                    let (mut a, mut b) = (c.load(at, bytes), c.load(second, bytes));
                    if size == 1 { a = c.extend(a, 32, true); b = c.extend(b, 32, true); }
                    set(c, true, t, a);
                    set(c, true, t2, b);
                }
                (false, false) => { let (a, b) = (gpr(c, t), gpr(c, t2)); c.store(at, bytes, a); c.store(second, bytes, b); }
            }
            if mode & 1 == 1 { c.set(n, moved); }
            true
        }
        3 if bits(w, 24, 2) == 0 => {   // from a place beside the code
            let at = c.imm(pc.wrapping_add(signed(bits(w, 5, 19), 19) << 2));
            match (vector, size) {
                (false, 0 | 1) => { let v = c.load(at, 4 << size); set(c, true, t, v); }
                (false, 2) => { let v = c.load(at, 4); let v = c.extend(v, 32, true); set(c, true, t, v); }
                (true, 0 | 1) => { let q = c.load_float(at, 4 << size); c.setq(t, q); }
                (true, 2) => { let q = c.loadq(at); c.setq(t, q); }
                _ => return size == 3,
            }
            true
        }
        7 if bits(w, 24, 2) == 1 => {   // base and offset
            let scale = if vector && bits(w, 23, 1) == 1 { 4 } else { size };
            let (base, by) = (c.get(n), c.imm((bits(w, 10, 12) as u64) << scale));
            let at = c.int(Int::Add, base, by);
            load_store(c, w, at)
        }
        7 if bits(w, 24, 2) == 0 && bits(w, 21, 1) == 0 => {   // small signed offset, before or after
            let (mode, by) = (bits(w, 10, 2), c.imm(signed(bits(w, 12, 9), 9)));
            let base = c.get(n);
            let moved = c.int(Int::Add, base, by);
            let done = load_store(c, w, if mode == 1 { base } else { moved });
            if mode & 1 == 1 { c.set(n, moved); }
            done
        }
        7 if bits(w, 24, 2) == 0 && bits(w, 10, 2) == 2 => {   // base and register
            let scale = if vector && bits(w, 23, 1) == 1 { 4 } else { size };
            let (base, index) = (c.get(n), gpr(c, m));
            let index = extended(c, index, bits(w, 13, 3), scale * bits(w, 12, 1));
            let at = c.int(Int::Add, base, index);
            load_store(c, w, at)
        }
        7 if bits(w, 24, 2) == 0 && bits(w, 10, 2) == 0 && !vector => {   // atomic memory operations
            let (o3, opc, bytes, at) = (bits(w, 15, 1), bits(w, 12, 3), 1 << size, c.get(n));
            if o3 == 1 && opc == 4 { let v = c.load(at, bytes); set(c, true, t, v); return true; }   // ldapr
            let op = match (o3, opc) { (0, 0) => Swap::Add, (0, 1) => Swap::Clear, (0, 2) => Swap::Xor, (0, 3) => Swap::Set, (1, 0) => Swap::Swap, _ => return false };
            let v = gpr(c, m);
            let old = c.swap(op, at, bytes, v);
            set(c, true, t, old);
            true
        }
        1 if !vector => {   // exclusive, ordered, compare and swap
            let (o2, load, o1, o0, bytes) = (bits(w, 23, 1), bits(w, 22, 1), bits(w, 21, 1), bits(w, 15, 1), 1 << size);
            let _ = o0;
            let at = c.get(n);
            match (o2, o1, load) {
                (1, 1, _) => { let (old, new) = (gpr(c, m), gpr(c, t)); let r = c.compare_swap(at, bytes, old, new); set(c, true, m, r); }
                (1, 0, 1) => { let v = c.load(at, bytes); set(c, true, t, v); }
                (1, 0, 0) => { let v = gpr(c, t); c.store(at, bytes, v); }
                (0, 0, 1) => { let v = c.load(at, bytes); c.reserve(at, v); set(c, true, t, v); }
                (0, 0, 0) => {   // stores when memory still holds what was read there
                    let (place, old) = c.reserved();
                    let new = gpr(c, t);
                    let seen = c.compare_swap(at, bytes, old, new);
                    let (same, there, one) = (c.is(Is::Eq, seen, old), c.is(Is::Eq, place, at), c.imm(1));
                    let ok = c.int(Int::And, same, there);
                    let failed = c.int(Int::Xor, ok, one);
                    set(c, false, m, failed);
                }
                _ => return false,
            }
            true
        }
        _ => false,
    }
}

fn register<C: Cpu>(c: &mut C, w: u32, d: u32, n: u32, m: u32, wide: bool) -> bool {
    let opc = bits(w, 29, 2);
    let size = if wide { 64 } else { 32 };
    let zero = c.imm(0);
    match bits(w, 24, 5) {
        0x0a => {   // and, orr, eor, with a shifted and maybe inverted register
            let (a, b, by) = (gpr(c, n), gpr(c, m), bits(w, 10, 6));
            let b = if by == 0 { b } else { let by = c.imm(by as u64); shifted(c, wide, b, bits(w, 22, 2), by) };
            let ones = c.imm(u64::MAX);
            let b = if bits(w, 21, 1) == 1 { c.int(Int::Xor, b, ones) } else { b };
            let r = logic(c, wide, opc, a, b);
            set(c, wide, d, r);
        }
        0x0b if bits(w, 21, 1) == 0 => {   // add, sub, shifted
            let (a, b, by) = (gpr(c, n), gpr(c, m), bits(w, 10, 6));
            let b = if by == 0 { b } else { let by = c.imm(by as u64); shifted(c, wide, b, bits(w, 22, 2), by) };
            let r = add_sub(c, wide, opc & 2 != 0, opc & 1 != 0, a, b);
            set(c, wide, d, r);
        }
        0x0b => {   // add, sub, extended
            let (a, b) = (c.get(n), gpr(c, m));
            let b = extended(c, b, bits(w, 13, 3), bits(w, 10, 3));
            let r = add_sub(c, wide, opc & 2 != 0, opc & 1 != 0, a, b);
            if opc & 1 != 0 { set(c, wide, d, r); } else { c.set(d, r); }
        }
        0x1b => {   // multiply
            let (a, b, plus, minus) = (gpr(c, n), gpr(c, m), bits(w, 10, 5), bits(w, 15, 1) == 1);
            let kind = bits(w, 21, 3);
            let r = match kind {
                0 => c.int(Int::Mul, a, b),
                1 | 5 => { let (a, b) = (c.extend(a, 32, kind == 1), c.extend(b, 32, kind == 1)); c.int(Int::Mul, a, b) }
                2 | 6 => { let r = c.int(if kind == 2 { Int::SMulHi } else { Int::UMulHi }, a, b); set(c, true, d, r); return true; }
                _ => return false,
            };
            let r = if plus == 31 && !minus { r } else { let p = gpr(c, plus); c.int(if minus { Int::Sub } else { Int::Add }, p, r) };
            set(c, wide, d, r);
        }
        0x1a => match (bits(w, 21, 3), bits(w, 30, 1)) {
            (0, _) if bits(w, 10, 6) == 0 => {   // adc, sbc
                let (a, b, ones, one) = (gpr(c, n), gpr(c, m), c.imm(u64::MAX), c.imm(1));
                let b = if opc & 2 != 0 { c.int(Int::Xor, b, ones) } else { b };
                let (a, b) = (narrow(c, wide, a), narrow(c, wide, b));
                let carry = c.flags()[2];
                let ab = c.int(Int::Add, a, b);
                let r = c.int(Int::Add, ab, carry);
                let r = narrow(c, wide, r);
                if opc & 1 != 0 {
                    let [sn, z, _, v] = add_flags(c, wide, a, b, r);
                    let (below, equal) = (c.is(Is::Below, r, a), c.is(Is::Eq, r, a));
                    let equal = c.int(Int::And, equal, carry);
                    let cy = c.int(Int::Or, below, equal);
                    c.set_flags([sn, z, cy, v]);
                }
                let _ = one;
                set(c, wide, d, r);
            }
            (2, _) => {   // ccmp, ccmn
                let holds = c.condition(bits(w, 12, 4));
                let a = gpr(c, n);
                let b = if bits(w, 11, 1) == 1 { c.imm(m as u64) } else { gpr(c, m) };
                let (a, b) = (narrow(c, wide, a), narrow(c, wide, b));
                let now = if opc & 2 != 0 { sub_flags(c, wide, a, b) } else { let r = c.int(Int::Add, a, b); let r = narrow(c, wide, r); add_flags(c, wide, a, b, r) };
                let mut f = now;
                for (i, f) in f.iter_mut().enumerate() { let other = c.imm((w >> (3 - i) & 1) as u64); *f = c.select(holds, now[i], other); }
                c.set_flags(f);
            }
            (4, _) => {   // csel, csinc, csinv, csneg
                let holds = c.condition(bits(w, 12, 4));
                let (a, mut b, one, ones) = (gpr(c, n), gpr(c, m), c.imm(1), c.imm(u64::MAX));
                if opc & 2 != 0 { b = c.int(Int::Xor, b, ones); }
                if bits(w, 10, 1) == 1 { b = c.int(Int::Add, b, one); }
                let r = c.select(holds, a, b);
                set(c, wide, d, r);
            }
            (6, 0) => {   // division, shifts by a register, signing
                let (a, b) = (gpr(c, n), gpr(c, m));
                let r = match bits(w, 10, 6) {
                    2 => { let (a, b) = (narrow(c, wide, a), narrow(c, wide, b)); c.int(Int::UDiv, a, b) }
                    3 if wide => c.int(Int::SDiv, a, b),
                    3 => { let (a, b) = (c.extend(a, 32, true), c.extend(b, 32, true)); c.int(Int::SDiv, a, b) }
                    k @ 8..=11 => { let mask = c.imm(size - 1); let by = c.int(Int::And, b, mask); shifted(c, wide, a, k & 3, by) }
                    _ => return false,
                };
                set(c, wide, d, r);
            }
            (6, 1) if m == 1 => {   // sign and check with any registers
                let (kind, z) = (bits(w, 10, 3), bits(w, 13, 1));
                let (p, context) = (gpr(c, d), if z == 1 { zero } else { c.get(n) });
                let r = if kind & 4 == 0 { pac(c, p, context, kind as usize & 3) } else { aut(c, p, context, kind as usize & 3) };
                set(c, true, d, r);
            }
            (6, 1) => {
                let a = gpr(c, n);
                let up = c.imm(32);
                let r = match bits(w, 10, 6) {
                    0 => { let r = c.reverse_bits(a); if wide { r } else { c.int(Int::Shr, r, up) } }
                    1 => {
                        let (eight, mask) = (c.imm(8), c.imm(0x00ff_00ff_00ff_00ff));
                        let (h, l) = (c.int(Int::Shr, a, eight), c.int(Int::And, a, mask));
                        let (h, l) = (c.int(Int::And, h, mask), c.int(Int::Shl, l, eight));
                        c.int(Int::Or, h, l)
                    }
                    2 if !wide => { let r = c.reverse_bytes(a); c.int(Int::Shr, r, up) }
                    2 => { let r = c.reverse_bytes(a); c.int(Int::Ror, r, up) }
                    3 => c.reverse_bytes(a),
                    4 => { let a = narrow(c, wide, a); let r = c.clz(a); if wide { r } else { c.int(Int::Sub, r, up) } }
                    _ => return false,
                };
                set(c, wide, d, r);
            }
            _ => return false,
        },
        _ => return false,
    }
    true
}

fn floating<C: Cpu>(c: &mut C, w: u32, d: u32, n: u32, m: u32) -> bool {
    let double = bits(w, 22, 2) == 1;
    let zero = c.imm(0);
    if w >> 24 == 0x1f && bits(w, 22, 2) < 2 {   // fmadd and its kin
        let (mut a, b, mut plus) = (c.getq(n), c.getq(m), c.getq(bits(w, 10, 5)));
        let (o1, o0) = (bits(w, 21, 1), bits(w, 15, 1));
        if o1 != o0 { a = c.float(Float::Neg, double, a, a); }
        if o1 == 1 { plus = c.float(Float::Neg, double, plus, plus); }
        let r = c.fma(double, a, b, plus);
        c.setq(d, r);
        return true;
    }
    if w & 0x7f20_0000 == 0x1e20_0000 && bits(w, 22, 2) < 2 {
        if bits(w, 10, 6) == 0 {   // to and from whole numbers
            let wide = w >> 31 == 1;
            match (bits(w, 19, 2), bits(w, 16, 3)) {
                (0, k @ (2 | 3)) => { let v = gpr(c, n); let v = if wide { v } else { c.extend(v, 32, k == 2) }; let q = c.from_int(double, v, k == 2); c.setq(d, q); }
                (3, k @ (0 | 1)) => { let q = c.getq(n); let v = c.to_int(double, q, k == 0, wide); set(c, wide, d, v); }
                (0, 6) => { let q = c.getq(n); let v = c.low(q); set(c, wide, d, v); }
                (0, 7) => { let v = gpr(c, n); let v = narrow(c, wide, v); let q = c.q(v, zero); c.setq(d, q); }
                _ => return false,
            }
            return true;
        }
        if w >> 31 == 1 { return false; }
        match bits(w, 10, 2) {
            0 if bits(w, 12, 1) == 1 => {   // fmov with a number
                let (i, sign) = (bits(w, 13, 8) as u64, bits(w, 20, 1) as u64);
                let (b, low) = (i >> 6 & 1, i & 0x3f);
                let v = if double { sign << 63 | (b ^ 1) << 62 | (b * 0xff) << 54 | low << 48 } else { sign << 31 | (b ^ 1) << 30 | (b * 0x1f) << 25 | low << 19 };
                let v = c.imm(v);
                let q = c.q(v, zero);
                c.setq(d, q);
            }
            0 if bits(w, 10, 4) == 8 => {   // fcmp
                let a = c.getq(n);
                let b = if bits(w, 3, 1) == 1 { c.q(zero, zero) } else { c.getq(m) };
                let [less, equal, unordered] = c.float_compare(double, a, b);
                let one = c.imm(1);
                let carry = c.int(Int::Xor, less, one);   // not less, so also when unordered
                c.set_flags([less, equal, carry, unordered]);
            }
            0 if bits(w, 10, 5) == 16 => {   // one operand
                let q = c.getq(n);
                let r = match bits(w, 15, 6) {
                    0 => { let v = c.low(q); let v = narrow(c, double, v); c.q(v, zero) }
                    1 => c.float(Float::Abs, double, q, q),
                    2 => c.float(Float::Neg, double, q, q),
                    3 => c.float(Float::Sqrt, double, q, q),
                    4 | 5 => c.convert(!double, q),
                    _ => return false,
                };
                c.setq(d, r);
            }
            2 => {
                let (a, b) = (c.getq(n), c.getq(m));
                let r = match bits(w, 12, 4) {
                    0 => c.float(Float::Mul, double, a, b),
                    1 => c.float(Float::Div, double, a, b),
                    2 => c.float(Float::Add, double, a, b),
                    3 => c.float(Float::Sub, double, a, b),
                    8 => { let r = c.float(Float::Mul, double, a, b); c.float(Float::Neg, double, r, r) }
                    _ => return false,
                };
                c.setq(d, r);
            }
            3 => {   // fcsel
                let holds = c.condition(bits(w, 12, 4));
                let (a, b) = (c.getq(n), c.getq(m));
                let (a, b) = (c.low(a), c.low(b));
                let r = c.select(holds, a, b);
                let r = narrow(c, double, r);
                let q = c.q(r, zero);
                c.setq(d, q);
            }
            _ => return false,
        }
        return true;
    }
    if w & 0x7f3e_0000 == 0x1e02_0000 && bits(w, 22, 2) < 2 {   // from whole numbers with a binary point
        let (wide, signed, places) = (w >> 31 == 1, bits(w, 16, 1) == 0, 64 - bits(w, 10, 6) as u64);
        let (v, by) = (gpr(c, n), c.imm(if double { (1023 - places) << 52 } else { (127 - places) << 23 }));
        let v = if wide { v } else { c.extend(v, 32, signed) };
        let (q, by) = (c.from_int(double, v, signed), c.q(by, zero));
        let q = c.float(Float::Mul, double, q, by);
        c.setq(d, q);
        return true;
    }
    match w {
        _ if w & 0xbff8_fc00 == 0x2f00_e400 && bits(w, 16, 3) == 0 && bits(w, 5, 5) == 0 || w & 0xbff8_ffe0 == 0x0f00_0400 || w & 0xffff_ffe0 == 0x2f00_e400 => { let q = c.q(zero, zero); c.setq(d, q); }   // movi #0
        _ if w & 0xffe0_fc00 == 0x4ea0_1c00 && n == m => { let q = c.getq(n); c.setq(d, q); }   // mov
        _ if w & 0xffff_fc00 == 0x4e08_3c00 => { let q = c.getq(n); let v = c.low(q); set(c, true, d, v); }
        _ if w & 0xffff_fc00 == 0x4e18_3c00 => { let q = c.getq(n); let v = c.high(q); set(c, true, d, v); }
        _ if w & 0xffff_fc00 == 0x4e08_0c00 => { let v = gpr(c, n); let q = c.q(v, v); c.setq(d, q); }   // dup
        _ => return false,
    }
    true
}
