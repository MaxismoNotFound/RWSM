//! The test programs. The same code runs on this PC's processor, in QEMU's ARM emulator and in the prototype, and the
//! results have to be equal.
use core::fmt::Write;
use core::hint::black_box;
use core::sync::atomic::{AtomicU64, Ordering::*};

pub const HEAP: usize = 64 << 20;
pub const ROUNDS: usize = 3;
type Work = fn(&mut [u64]) -> u64;
/// Name, program, and whether only its first run counts.
pub const ALL: [(&str, Work, bool); 11] = [
    ("integer", integer, false), ("sort", sort, false), ("hash table", hash_table, false), ("calls", calls, false), ("text", text, false),
    ("sha256", sha256, false), ("floating point", floating, false), ("copy", copy, false), ("atomics", atomics, false), ("code run 8 times", few, true), ("code run 200 times", many, true),
];

fn random(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }

fn integer(_: &mut [u64]) -> u64 {
    let (mut s, mut sum) = (1, 0u64);
    for i in 0..30_000_000u64 {
        let r = random(&mut s);
        sum = sum.rotate_left(5) ^ r.wrapping_mul(i | 1);
        if r & 0x30 == 0 { sum = sum.wrapping_add(r >> 7); }
    }
    sum
}

fn sort(heap: &mut [u64]) -> u64 {
    let (mut s, v) = (7, &mut heap[..1_000_000]);
    for x in v.iter_mut() { *x = random(&mut s); }
    v.sort_unstable();
    v.iter().step_by(1000).fold(0, |a: u64, &x| a.wrapping_mul(31).wrapping_add(x))
}

fn hash_table(heap: &mut [u64]) -> u64 {
    const SIZE: usize = 1 << 21;
    let table = &mut heap[..SIZE * 2];
    table.fill(0);
    let slot = |k: u64| k.wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> 43;
    let mut s = 3;
    for i in 0..1_000_000u64 {
        let k = random(&mut s) | 1;
        let mut at = slot(k);
        while table[at * 2] != 0 && table[at * 2] != k { at = (at + 1) % SIZE; }
        table[at * 2] = k;
        table[at * 2 + 1] = i;
    }
    let (mut s, mut sum) = (3, 0u64);
    for i in 0..2_000_000u64 {
        if i == 1_000_000 { s = 99; }   // keys that aren't there
        let k = random(&mut s) | 1;
        let mut at = slot(k);
        while table[at * 2] != 0 && table[at * 2] != k { at = (at + 1) % SIZE; }
        sum = sum.wrapping_add(table[at * 2 + 1]);
    }
    sum
}

trait Shape { fn area(&self, by: u64) -> u64; }
struct A(u64); struct B(u64, u64); struct C(u64);
impl Shape for A { #[inline(never)] fn area(&self, by: u64) -> u64 { self.0 * by } }
impl Shape for B { #[inline(never)] fn area(&self, by: u64) -> u64 { self.0 * self.1 + by } }
impl Shape for C { #[inline(never)] fn area(&self, by: u64) -> u64 { helper(self.0 ^ by) } }
#[inline(never)] fn helper(x: u64) -> u64 { x.wrapping_mul(7) >> 1 }
#[inline(never)] fn fib(n: u64) -> u64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }

fn calls(_: &mut [u64]) -> u64 {
    let shapes: [&dyn Shape; 5] = [&A(3), &B(4, 5), &C(9), &A(8), &B(1, 2)];
    let (mut sum, mut s) = (black_box(fib(black_box(34))), 5);
    for _ in 0..10_000_000 { let r = random(&mut s); sum = sum.wrapping_add(black_box(shapes[(r % 5) as usize]).area(r & 0xff)); }
    sum
}

struct Out<'a>(&'a mut [u8], usize);
impl Write for Out<'_> { fn write_str(&mut self, s: &str) -> core::fmt::Result { self.0[self.1..self.1 + s.len()].copy_from_slice(s.as_bytes()); self.1 += s.len(); Ok(()) } }

fn text(heap: &mut [u64]) -> u64 {
    let bytes = unsafe { core::slice::from_raw_parts_mut(heap.as_mut_ptr().cast::<u8>(), 32 << 20) };
    let (mut out, mut s) = (Out(bytes, 0), 11);
    for i in 0..100_000 { let r = random(&mut s); write!(out, "{{\"id\": {i}, \"name\": \"n\u{e9}{:x}\", \"value\": -{}}},\n", r >> 40, r % 100_000).unwrap(); }
    let length = out.1;
    let (mut sum, text) = (0u64, core::str::from_utf8(&bytes[..length]).unwrap());
    for line in text.lines() {
        for part in line.trim_matches(|c| c == '{' || c == '}' || c == ',').split(", ") {
            let (key, value) = part.split_once(": ").unwrap();
            sum = sum.wrapping_mul(33).wrapping_add(key.len() as u64);
            match value.parse::<i64>() { Ok(n) => sum = sum.wrapping_add(n as u64), Err(_) => for c in value.chars() { sum = sum.wrapping_mul(31) ^ c as u64; } }
        }
    }
    sum
}

const K: [u32; 64] = {
    // The first 32 bits of the cube roots of the first 64 primes, worked out with whole numbers.
    let (mut k, mut p, mut n) = ([0; 64], 2u128, 0);
    while n < 64 {
        let (mut d, mut prime) = (2, true);
        while d * d <= p { if p % d == 0 { prime = false; } d += 1; }
        if prime {
            let (mut low, mut high) = (0u128, 1 << 36);
            while low + 1 < high { let m = (low + high) / 2; if m * m * m <= p << 96 { low = m; } else { high = m; } }
            k[n] = low as u32;
            n += 1;
        }
        p += 1;
    }
    k
};

fn sha256(heap: &mut [u64]) -> u64 {
    let data = unsafe { core::slice::from_raw_parts_mut(heap.as_mut_ptr().cast::<u32>(), 4 << 20) };
    for (i, d) in data.iter_mut().enumerate() { *d = i as u32; }
    let mut h = [0x6a09_e667u32, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];
    for block in data.chunks_exact(16) {
        let mut w = [0; 64];
        for i in 0..16 { w[i] = u32::from_be(block[i]); }
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            w[i] = w[i - 16].wrapping_add(a.rotate_right(7) ^ a.rotate_right(18) ^ a >> 3).wrapping_add(w[i - 7]).wrapping_add(b.rotate_right(17) ^ b.rotate_right(19) ^ b >> 10);
        }
        let mut v = h;
        for i in 0..64 {
            let t = v[7].wrapping_add(v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25)).wrapping_add(v[4] & v[5] ^ !v[4] & v[6]).wrapping_add(K[i]).wrapping_add(w[i]);
            let u = (v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22)).wrapping_add(v[0] & v[1] ^ v[0] & v[2] ^ v[1] & v[2]);
            v = [t.wrapping_add(u), v[0], v[1], v[2], v[3].wrapping_add(t), v[4], v[5], v[6]];
        }
        for (h, v) in h.iter_mut().zip(v) { *h = h.wrapping_add(v); }
    }
    (h[0] as u64) << 32 | h[7] as u64
}

fn floating(heap: &mut [u64]) -> u64 {
    const N: usize = 160;
    let m = unsafe { core::slice::from_raw_parts_mut(heap.as_mut_ptr().cast::<f64>(), 3 * N * N) };
    let (a, rest) = m.split_at_mut(N * N);
    let (b, c) = rest.split_at_mut(N * N);
    for i in 0..N * N { a[i] = (i % 97) as f64 * 0.5; b[i] = (i % 89) as f64 - 40.0; }
    for i in 0..N { for j in 0..N {
        let mut sum = 0.0;
        for k in 0..N { sum += a[i * N + k] * b[k * N + j]; }
        c[i * N + j] = sum;
    } }
    // Planets: divisions and roots.
    let mut p = [[0.0f64, 0.0, 1.0, 0.0, 0.0], [5.0, 0.0, 0.01, 0.0, 0.4], [0.0, 9.0, 0.02, -0.3, 0.0], [-14.0, 2.0, 0.003, 0.0, -0.25]];
    for _ in 0..300_000 {
        for i in 0..4 { for j in 0..4 { if i != j {
            let (dx, dy) = (p[j][0] - p[i][0], p[j][1] - p[i][1]);
            let d2 = dx * dx + dy * dy + 0.01;
            let f = p[j][2] / (d2 * root(d2)) * 0.01;
            p[i][3] += dx * f;
            p[i][4] += dy * f;
        } } }
        for q in &mut p { q[0] += q[3] * 0.01; q[1] += q[4] * 0.01; }
    }
    c.iter().fold(0u64, |s, x| s.rotate_left(3) ^ x.to_bits()) ^ p[1][0].to_bits() ^ p[3][1].to_bits()
}

#[cfg(target_arch = "aarch64")]
fn root(x: f64) -> f64 { let r; unsafe { core::arch::asm!("fsqrt {:d}, {:d}", out(vreg) r, in(vreg) x, options(pure, nomem, nostack)); } r }
#[cfg(target_arch = "x86_64")]
fn root(x: f64) -> f64 { x.sqrt() }

/// Not the library's: that is other code on each processor.
#[inline(never)]
fn move_bytes(from: &[u8], to: &mut [u8]) {
    let (big, small) = from.as_chunks::<16>();
    let (to_big, to_small) = to.as_chunks_mut::<16>();
    for (t, f) in to_big.iter_mut().zip(big) { *t = *f; }
    for (t, f) in to_small.iter_mut().zip(small) { *t = *f; }
}

fn copy(heap: &mut [u64]) -> u64 {
    let bytes = unsafe { core::slice::from_raw_parts_mut(heap.as_mut_ptr().cast::<u8>(), 32 << 20) };
    for (i, b) in bytes[..1 << 20].iter_mut().enumerate() { *b = i as u8; }
    let mut s = 17;
    for _ in 0..3_000_000 {   // as programs do: mostly short
        let r = random(&mut s);
        let (from, to, n) = ((r & 0xfffff) as usize, (16 << 20) + (r >> 20 & 0xfffff) as usize, (r >> 40 & if r >> 60 == 0 { 0xfff } else { 0x7f }) as usize);
        let (a, b) = bytes.split_at_mut(16 << 20);
        move_bytes(&a[from..from + n], &mut b[to - (16 << 20)..][..n]);
    }
    bytes[16 << 20..17 << 20].iter().step_by(13).fold(0, |a: u64, &b| a.wrapping_mul(31).wrapping_add(b as u64))
}

fn atomics(_: &mut [u64]) -> u64 {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static LOCK: AtomicU64 = AtomicU64::new(0);
    COUNT.store(0, SeqCst);
    let mut sum = 0u64;
    for i in 0..5_000_000 {
        while LOCK.compare_exchange(0, 1, Acquire, Relaxed).is_err() {}
        sum = sum.wrapping_add(COUNT.fetch_add(i, AcqRel));
        LOCK.store(0, Release);
    }
    sum
}

/// Thousands of different functions, each run a few times: what starting macOS is mostly like.
#[inline(never)]
fn one<const N: u64>(x: u64, m: &mut [u64]) -> u64 {
    let mut v = x ^ N.wrapping_mul(0x0123_4567_89ab_cdef);
    let at = (v >> 5) as usize % m.len();
    if m[at] & 1 == N & 1 { v = v.wrapping_add(N * 3); m[at] ^= v; } else { v = helper(v) ^ N; }
    let mut i = 0;
    while i < N % 4 + 1 { v = v.rotate_left((N % 31) as u32 + 1).wrapping_add(m[(at + i as usize * 7) % m.len()]); i += 1; }
    match v % 5 { 0 => v ^= N << 9, 1 => v = v.wrapping_mul(N | 1), 2 => m[(N % 100) as usize] = v, 3 => v = helper(v), _ => v = v.wrapping_sub(N) }
    if v > N << 40 { v ^ v >> 11 } else { v.wrapping_add(N) }
}
type One = fn(u64, &mut [u64]) -> u64;
macro_rules! table { ($($h:literal)*) => { [$(table!(@ $h, 0 1 2 3 4 5 6 7 8 9)),*] };
    (@ $h:literal, $($t:literal)*) => { [$(table!(@@ ($h * 100 + $t * 10), 0 1 2 3 4 5 6 7 8 9)),*] };
    (@@ $b:expr, $($o:literal)*) => { [$(one::<{ $b + $o }> as One),*] }; }
static FUNCTIONS: [[[One; 10]; 10]; 40] = table!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39);

fn few(heap: &mut [u64]) -> u64 { run_all(heap, 8) }
fn many(heap: &mut [u64]) -> u64 { run_all(heap, 200) }
fn run_all(heap: &mut [u64], times: usize) -> u64 {
    let memory = &mut heap[..4096];
    for (i, m) in memory.iter_mut().enumerate() { *m = i as u64 * 77; }
    let mut v = 1;
    for _ in 0..times { for f in FUNCTIONS.iter().flatten().flatten() { v = black_box(f)(v, memory); } }
    v
}
