//! Runs the shaders of tests/shaders.metal, as macOS sent them, on every GPU of this PC and compares with the right results, which are worked out here on the processor. Without a GPU nothing is run.
mod vulkan;
use ash::vk;
use rwsm_gpu::{translate, Shader};
use std::collections::HashMap;
use vulkan::{Drawing, Gpu, Things};

macro_rules! shaders { ($($n:ident)*) => { &[$((stringify!($n), include_bytes!(concat!("shaders/", stringify!($n), ".metallib")))),*] } }
const SHADERS: &[(&str, &[u8])] = shaders!(work integers longs floats vectors small structs arrays branches group pointers calls constants positions textures more_textures samplers more_samplers arguments shared_groups groups_of_threads vs fs placed split only_depth samples dots old_work old_vs old_fs);
/// What a fragment shader gets comes from its vertex shader.
const PAIRS: &[(&str, &str)] = &[("fs", "vs"), ("split", "placed"), ("only_depth", "placed"), ("samples", "dots"), ("old_fs", "old_vs")];

fn all() -> HashMap<&'static str, Shader> {
    let one = |name: &str, varyings: &[String]| translate(SHADERS.iter().find(|s| s.0 == name).unwrap().1, varyings).unwrap();
    SHADERS.iter().map(|&(name, _)| (name, match PAIRS.iter().find(|p| p.0 == name) { Some(p) => one(name, &one(p.1, &[]).varyings), None => one(name, &[]) })).collect()
}

/// Numbers that look like chance but are always the same.
fn chance(count: usize) -> Vec<u32> { let mut x = 0x2545_f491u32; (0..count).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x }).collect() }
fn f(x: u32) -> f32 { f32::from_bits(x) }
fn near(what: &str, got: f32, want: f32, by: f32) { assert!((got - want).abs() <= by * want.abs().max(1.0) || got == want, "{what}: {got} instead of {want}"); }
fn halved(x: f32) -> u16 { let b = x.to_bits(); let e = (b >> 23 & 0xff) as i32 - 112; (b >> 16 & 0x8000) as u16 | if e <= 0 { 0 } else { ((e as u32) << 10 | b >> 13 & 0x3ff) as u16 } }
fn half(x: u32) -> f32 { let (s, e, m) = (x >> 15 & 1, x >> 10 & 31, x & 0x3ff); let v = if e == 0 { m as f32 / 16_777_216.0 } else { f((e + 112) << 23 | m << 13) }; if s == 1 { -v } else { v } }
fn bilinear(texel: &dyn Fn(i32, i32) -> f32, size: i32, u: f32, v: f32) -> f32 {
    let (x, y) = (u * size as f32 - 0.5, v * size as f32 - 0.5);
    let (a, b, at) = (x - x.floor(), y - y.floor(), |i: f32, j: f32| texel((i as i32).clamp(0, size - 1), (j as i32).clamp(0, size - 1)));
    let (x, y) = (x.floor(), y.floor());
    (at(x, y) * (1.0 - a) + at(x + 1.0, y) * a) * (1.0 - b) + (at(x, y + 1.0) * (1.0 - a) + at(x + 1.0, y + 1.0) * a) * b
}

#[test]
fn right_results() {
    let shaders = all();
    let gpus = vulkan::all();
    if gpus.is_empty() { println!("no GPU with Vulkan 1.3: nothing was run"); }
    for mut g in gpus {
        println!("{}", g.name);
        for (name, s) in &shaders { if s.stage == rwsm_gpu::Stage::Compute { let room: Vec<_> = s.room.iter().map(|r| (r.0, r.1 * 16)).collect(); g.compute_pipeline(s, [4, 1, 1], &room); println!("  {name} is accepted"); } }
        numbers(&mut g, &shaders);
        memory(&mut g, &shaders);
        groups(&mut g, &shaders);
        textures(&mut g, &shaders);
        drawing(&mut g, &shaders);
        let mistakes = vulkan::MISTAKES.lock().unwrap();
        assert!(mistakes.is_empty(), "{}: {mistakes:#?}", g.name);
    }
}

/// Runs `threads` threads with buffer 0 for the results, 1 for the input, and what else there is.
fn run(g: &mut Gpu, s: &Shader, threads: u32, words: usize, input: &[u32], more: &[(u32, u64)]) -> Vec<u32> {
    let (out, from) = (g.put32(&vec![0xdead_beef; words]), g.put32(input));
    let things = Things { buffers: [(0, out), (1, from)].into_iter().chain(more.iter().copied()).collect(), ..Default::default() };
    g.compute(s, &things, [8, 1, 1], [threads / 8, 1, 1], [0; 3], &[]);
    g.get32(out, words)
}

fn numbers(g: &mut Gpu, all: &HashMap<&str, Shader>) {
    let input = chance(1024);
    for name in ["work", "old_work"] {
        let data = g.put32(&(0..64).map(|n| (n as f32 * 0.5).to_bits()).collect::<Vec<_>>());
        g.compute(&all[name], &Things { buffers: vec![(0, data)], ..Default::default() }, [16, 1, 1], [1, 1, 1], [0; 3], &[]);
        for (n, x) in g.get32(data, 64).into_iter().enumerate() {
            let mut v = n as f32 * 0.5;
            for _ in 0..256 { v = v.mul_add(0.999, [0.001, 0.002, 0.003, 0.004][n % 4]); }
            near(&format!("{name} {n}"), f(x), v, 1e-5);
        }
    }

    let r = run(g, &all["integers"], 64, 64 * 32, &input, &[]);
    for i in 0..64 {
        let (a, b) = (input[i], input[i + 1]);
        let (c, d) = (a as i32, b as i32);
        let (wide, k) = ((c as i64, d as i64), b & 15);
        let want = [a.wrapping_add(b), a.wrapping_mul(b), a / (b | 1), a % (b | 1), c.wrapping_div(d | 1) as u32, c.wrapping_rem(d | 1) as u32, a << (b & 31), (c >> (b & 31)) as u32,
            (a >> (b & 31)).leading_zeros(), (a << (b & 31)).trailing_zeros(), a.count_ones(), a.reverse_bits(), a.rotate_left(b & 31), (a as u64 * b as u64 >> 32) as u32, (wide.0 * wide.1 >> 32) as u32, a >> k & 511,
            ((c >> k) << 23 >> 23) as u32, a & !(0x7ff << 5) | (b & 0x7ff) << 5, a.abs_diff(b), c.unsigned_abs(), a.min(b), c.max(d) as u32, c.clamp(-1000, 1000) as u32, a.saturating_add(b),
            c.saturating_sub(d) as u32, (a as u64 + b as u64 >> 1) as u32, (wide.0 + wide.1 + 1 >> 1) as u32, if c < d { b } else { a }, a as i16 as u32 ^ b as u8 as u32, a as i8 as u32, if a > b { a & 0xffff } else { !b }, ((c & 0xfffff) * 13).wrapping_add(d) as u32];
        for (n, w) in want.iter().enumerate() { assert_eq!(r[i * 32 + n], *w, "integers: number {n} of {a:#x} and {b:#x}"); }
    }

    let r = run(g, &all["longs"], 64, 64 * 16, &input, &[]);
    for i in 0..64 {
        let at = |n: usize| input[i + n] as u64 | (input[i + n + 1] as u64) << 32;
        let (a, b) = (at(0), at(2));
        for (n, w) in [a.wrapping_add(b), a.wrapping_mul(b), a / (b >> 40 | 1), a >> (b & 63), ((a as i64) >> 7) as u64, (a < b) as u64, a.min(b), a as i32 as i64 as u64].into_iter().enumerate() { assert_eq!(r[i * 16 + n * 2] as u64 | (r[i * 16 + n * 2 + 1] as u64) << 32, w, "longs: number {n} of {a:#x} and {b:#x}"); }
    }

    let r = run(g, &all["floats"], 64, 64 * 48, &input, &[]);
    for i in 0..64 {
        let (a, b) = ((input[i] >> 8) as f32 / 16_777_216.0, (input[i + 1] >> 8) as f32 / 1_048_576.0 - 8.0);
        let (smooth, exponent) = (((b + 2.0) / 5.0).clamp(0.0, 1.0), b.abs().log2().floor() + 1.0);
        let mut three = [a, b, 0.5]; three.sort_by(f32::total_cmp);
        let pi = std::f32::consts::PI;
        let want = [b.sin(), b.cos(), a.tan(), a.asin(), a.acos(), b.atan(), a.atan2(b), b.exp(), b.exp2(), (a + 0.1).ln(), (a + 0.1).log2(), (a + 0.1).log10(), a.powf(2.5), (a + 0.1).powf(b), a.sqrt(), 1.0 / (a + 0.1).sqrt(),
            b.floor(), b.ceil(), b.round(), b.round_ties_even(), b.trunc(), b - b.floor(), b.abs(), b % 1.7, b.clamp(0.0, 1.0), a + (b - a) * 0.3, (b >= a) as u32 as f32, smooth * smooth * (3.0 - 2.0 * smooth), b.signum(), a * b + 1.5, a.copysign(b), a.min(b),
            three[2], three[1], b.clamp(-1.0, 1.0), a.sinh(), a.cosh(), b.tanh(), (a * pi).sin(), (a * pi).cos(), b / exponent.exp2(), exponent, a * 8.0, b.fract(), b.trunc(), b.sin(), b.cos(), (b - a).max(0.0)];
        for (n, w) in want.iter().enumerate() { near(&format!("floats: number {n} of {a} and {b}"), f(r[i * 48 + n]), *w, 2e-3); }
    }

    let r = run(g, &all["vectors"], 32, 32 * 32, &input, &[]);
    for i in 0..32 {
        let a: [f32; 4] = std::array::from_fn(|n| (input[i * 4 + n] & 0xffff) as f32 / 65536.0);
        let b: [f32; 4] = std::array::from_fn(|n| (input[i * 4 + 4 + n] >> 16) as f32 / 65536.0);
        let m = [a, b, [a[3], a[2], a[1], a[0]], [b[1], b[0], b[3], b[2]]];
        let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(x, y)| x * y).sum::<f32>();
        let length = |x: &[f32]| dot(x, x).sqrt();
        let cross = |x: &[f32], y: &[f32]| [x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]];
        let c = cross(&a, &b);
        let n = b.map(|x| x / length(&b[..3]));
        let k = dot(&a[..3], &n[..3]);
        let mut want: Vec<[f32; 4]> = vec![std::array::from_fn(|r| (0..4).map(|c| m[c][r] * a[c]).sum()), std::array::from_fn(|c| dot(&b, &m[c])), std::array::from_fn(|c| m[c][1])];
        want.push([dot(&a, &b), length(&a), length(&std::array::from_fn::<f32, 4, _>(|n| a[n] - b[n])), dot(&a[..3], &cross(&b, &[a[2], a[0], a[1]]))]);
        want.push([c[0], c[1], c[2], (0..4).any(|n| a[n] > b[n]) as u32 as f32]);
        want.push(a.map(|x| x / length(&a)));
        want.push([a[0] - 2.0 * k * n[0], a[1] - 2.0 * k * n[1], a[2] - 2.0 * k * n[2], a.iter().all(|&x| x > 0.001) as u32 as f32]);
        want.push(std::array::from_fn(|n| if a[n] < b[n] { b[n] } else { a[n] }));
        for (n, w) in want.iter().flatten().enumerate() { near(&format!("vectors: {i}, number {n}"), f(r[i * 32 + n]), *w, 1e-4); }
    }

    let halves: Vec<f32> = (0..64).map(|n| (n * 7 % 16) as f32 / 4.0 - if n % 3 == 0 { 2.0 } else { 0.0 }).collect();
    let bytes: Vec<u8> = halves.iter().flat_map(|h| halved(*h).to_le_bytes()).collect();
    let at = g.put(&bytes);
    let r = run(g, &all["small"], 16, 16 * 16, &input, &[(2, at)]);
    for i in 0..16 {
        let (a, h) = (input[i].to_le_bytes(), &halves[i * 4..i * 4 + 4]);
        let s = [input[i + 1] as i16, (input[i + 1] >> 16) as i16];
        let two = |x: u32, y: u32| x & 0xffff | y << 16;
        let four = |x: [u8; 4]| u32::from_le_bytes(x);
        let o = &r[i * 16..];
        for (n, w) in [(0, four([a[3].wrapping_add(1), a[2].wrapping_add(2), a[1].wrapping_add(3), a[0].wrapping_add(200)])), (1, two(s[0].wrapping_mul(7) as u32, s[1].wrapping_mul(-3) as u32)), (2, s[0] as u16 as u32 / 7), (5, h[3].to_bits()), (6, input[i]), (13, a[0] as i8 as u32)] { assert_eq!(o[n], w, "small: {i}, number {n}"); }
        for (n, x, y) in [(3, h[0] * h[2], h[1] * h[3]), (4, h[0].max(h[1]), h[2].abs().sqrt()), (11, a[0] as f32, s[1] as f32)] { near("small: first half", half(o[n] & 0xffff), x, 2e-3); near("small: second half", half(o[n] >> 16), y, 2e-3); }
        for (n, x) in [(7, h[0]), (7, h[1])].into_iter().enumerate().map(|(k, (n, x))| ((n, k), x)) { near("small: packed", (o[n.0] >> (n.1 * 16)) as i16 as f32 / 32767.0, (x / 4.0).clamp(-1.0, 1.0), 1e-4); }
        near("small: 8", f(o[8]), a[1] as f32 / 255.0, 1e-6); near("small: 9", f(o[9]), ((input[i] >> 16) as i16 as f32 / 32767.0).max(-1.0), 1e-6);
        for n in 0..4 { let want = (h[n] / 4.0).clamp(0.0, 1.0) * 255.0; assert!(((o[10] >> (n * 8) & 255) as f32 - want).abs() < 0.51, "small: 10, {n}: {:#x} instead of {want}", o[10]); }
        assert_eq!(o[12], if h[0] < 0.0 { 0 } else { (h[0] * 10.0) as u32 }, "small: 12");
        for n in 0..4 {
            let (x, most) = (a[n] as f32 / 255.0, if n == 3 { 3.0 } else { 1023.0 });
            let curve = if n == 3 { x } else if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
            assert!(((o[14] >> (n * 8) & 255) as f32 - curve * 255.0).abs() < 0.6, "small: 14, {n}: {:#x} from {:#x}", o[14], input[i]);
            assert!(((o[15] >> (n * 10) & most as u32) as f32 - x * most).abs() < 0.51, "small: 15, {n}: {:#x} from {:#x}", o[15], input[i]);
        }
    }
}

fn memory(g: &mut Gpu, all: &HashMap<&str, Shader>) {
    let input = chance(1024);
    // float3 a at 0; three times { float3 packed, uchar at 12, short2 at 16 } from 16; two columns of float3 from 80; last at 112.
    let mut from: Vec<u32> = (0..32).map(|n| (n as f32).to_bits()).collect();
    for k in 0..3 { from[7 + k * 5] = 0x55; from[8 + k * 5] = 0x0007_0003 + k as u32; }
    from[28] = 9;
    let at = g.put32(&from);
    let r = run(g, &all["structs"], 16, 16 * 32, &input, &[(3, at)]);
    for i in 0..16usize {
        let mut want = from.clone();
        for (n, v) in [(input[i] & 255) as f32, i as f32, 3.0].into_iter().enumerate() { want[n] = v.to_bits(); }
        for n in 0..3 { let p = 4 + i % 3 * 5 + n; want[p] = (f(want[p]) + 1.0).to_bits(); let (x, y) = (f(want[20 + n]), f(want[24 + n])); want[24 + n] = (x + 2.0 * y).to_bits(); }
        want[7 + (i + 1) % 3 * 5] = i as u32;
        want[18] = want[18] & 0xffff | (i as u32).wrapping_sub(5) << 16;
        want[28] = i as u32 * 9;
        // The gaps between the fields can hold anything.
        for n in (0..29).filter(|n| ![3, 19, 23, 27].contains(n)) { let mask = if [7, 12, 17].contains(&n) { 0xff } else { u32::MAX }; assert_eq!(r[i * 32 + n] & mask, want[n] & mask, "structs: {i}, number {n}"); }
    }

    let r = run(g, &all["arrays"], 64, 64 * 8, &input, &[]);
    let (table, colors) = ([3.0, 1.0, 4.0, 1.0, 5.0, 9.0, 2.0, 6.0f32], [[1, 2, 3], [40, 50, 60], [700, 800, 900], [1, 1, 2u32]]);
    for i in 0..64 {
        let mut a: Vec<u32> = input[i..i + 16].iter().map(|x| x & 1023).collect();
        a.sort();
        let mut t: Vec<[f32; 2]> = (0..4).map(|k| [table[(input[i] as usize).wrapping_add(k) & 7], k as f32]).collect();
        t[input[i + 1] as usize & 3][1] = 10.0;
        let sum = |n: usize| (t[0][n] + t[1][n] * 10.0 + t[2][n] * 100.0 + t[3][n] * 1000.0) as u32;
        let c = colors[input[i] as usize & 3];
        assert_eq!(r[i * 8..i * 8 + 8], [a[0], a[7], a[15], a[input[i] as usize & 15], sum(0), sum(1), c[1], c[input[i + 1] as usize % 3]], "arrays: {i}");
    }

    let r = run(g, &all["branches"], 256, 256 * 4, &input, &[]);
    for i in 0..256 { let want = branches(&input, i); assert_eq!(r[i * 4..i * 4 + want.len()], want, "branches: {i}"); }

    let other = chance(64).iter().map(|x| x ^ 0x1234_5678).collect::<Vec<_>>();
    let at = g.put32(&other);
    let r = run(g, &all["pointers"], 64, 128, &input, &[(2, at)]);
    for i in 0..64u32 {
        let x = input[i as usize];
        let list = if x & 1 == 1 { &input[3..] } else { &other[..] };
        let sum = list[..(x >> 1 & 7) as usize].iter().fold(0u32, |r, p| r.wrapping_mul(31).wrapping_add(*p));
        let (mut a, mut b) = ([i, 2, 3], [4, 5, i]);
        (if x & 2 != 0 { &mut a } else { &mut b })[input[i as usize + 1] as usize % 3] += 10;
        assert_eq!(r[i as usize * 2..][..2], [sum, a[0] + a[1] * 100 + a[2] * 10000 + b[0] * 3 + b[1] * 7 + b[2] * 11], "pointers: {i}");
    }

    let r = run(g, &all["calls"], 64, 256, &input, &[]);
    let turned = |v: [f32; 2], n: u32| { let len = v[0].hypot(v[1]); if n & 1 == 1 { return ([-v[1], v[0]], len); } let mut v = v; for _ in 0..n { v = v.map(|x| x * 0.5 + 1.0); } (v, len) };
    for i in 0..64 {
        let (a, l) = turned([(input[i] & 15) as f32, 3.0], i as u32);
        let (b, l2) = turned(a, input[i] & 3);
        for (n, w) in [b[0], b[1], l, l2].into_iter().enumerate() { near(&format!("calls: {i}, number {n}"), f(r[i * 4 + n]), w, 1e-5); }
    }
    let r = run(g, &all["constants"], 64, 64, &input, &[]);
    for i in 0..64 { assert_eq!(f(r[i]), 21.0 + (input[i] & 7) as f32, "constants: {i}"); }
}

/// The same as the shader.
fn branches(input: &[u32], i: usize) -> Vec<u32> {
    let (mut a, mut n, mut r) = (input[i], 0u32, 0u32);
    loop {
        n += 1;
        if a & 7 == 3 { r = r.wrapping_add(100); a = a.wrapping_mul(5).wrapping_add(1); if n > 6 { break; } continue; }
        if a & 1 == 1 {
            r ^= a;
            if input[a as usize & 63] > 0x8000_0000 {
                r = r.wrapping_add(7);
                for k in 0..a & 15 {
                    if input[(k + n) as usize] & 16 != 0 { r = r.wrapping_add(k); if input[k as usize] & 32 != 0 { r = r.wrapping_mul(3); break; } } else if k == 9 { return vec![r, 77]; }
                    r = r.wrapping_add(1);
                }
            }
        }
        match a & 15 { 0 => r = r.wrapping_add(3), 4 => r = r.wrapping_add(2), 2 => r = r.wrapping_add(if n == 3 { 4 } else { 12 }), 8 => { a = a.wrapping_add(3); continue } 14 | 12 => r = r.wrapping_mul(2).wrapping_add(1), _ => r ^= 0x55 }
        a = a >> 1 ^ if a & 1 == 1 { 0xedb8_8320 } else { 0 };
        if n > 20 || r & 0xff == 0x42 { break; }
    }
    loop { r = r.wrapping_add(a & 3); a >>= 2; if a == 0 || r % 11 == 5 { break; } }
    r = r.wrapping_add(if r & 1 == 1 && a > 2 || n == 21 && r & 6 == 0 { 1000 } else { 1 });
    vec![r, n, a]
}

fn groups(g: &mut Gpu, all: &HashMap<&str, Shader>) {
    let input = chance(1024);
    let (out, from, sums) = (g.put32(&[0; 256]), g.put32(&input), g.put32(&[0; 8]));
    g.compute(&all["group"], &Things { buffers: vec![(0, out), (1, from), (4, sums)], ..Default::default() }, [16, 1, 1], [4, 1, 1], [0; 3], &[(0, 64)]);
    let (r, x) = (g.get32(out, 256), &input[..64]);
    for i in 0..64 {
        let (group, l) = (&x[i / 16 * 16..i / 16 * 16 + 16], i % 16);
        assert_eq!(r[i * 4..i * 4 + 4], [group[(l + 1) % 16], 5 + group.iter().map(|x| x & 255).sum::<u32>(), (l as u32 & 3) * 100 + i as u32 / 16 * 10 + 2, (l as u32 + 5 & 15) * 3], "group: {i}");
    }
    assert_eq!(g.get32(sums, 5), [x.iter().map(|x| x & 0xffff).sum(), *x.iter().max().unwrap(), x.iter().fold(0, |a, b| a ^ b), x.iter().fold(0, |a, b| a | b & 0xf0f), 192], "group: sums");

    // The whole grid in one go, and its second half alone.
    for base in [0, 1] {
        let out = g.put32(&[0; 8 * 6 * 4 * 4]);
        g.compute(&all["positions"], &Things { buffers: vec![(0, out)], ..Default::default() }, [4, 3, 2], [2, 2, 2 - base], [0, 0, base], &[]);
        let r = g.get32(out, 8 * 6 * 4 * 4);
        for z in base * 2..4 { for y in 0..6 { for x in 0..8 {
            let at = ((x + y * 8 + z * 48) * 4) as usize;
            assert_eq!(r[at..at + 4], [x | y << 8 | z << 16 | (x % 4 + y % 3 * 4 + z % 2 * 12) << 24, x % 4 | (y % 3) << 8 | (z % 2) << 16, x / 4 | (y / 3) << 8 | (z / 2) << 16, 4 | 3 << 8 | 2 << 16 | 2 << 24], "positions: {x} {y} {z}");
        } } }
    }

    let r = run(g, &all["shared_groups"], 64, 128, &input, &[]);
    for group in r.chunks(16) { let mut n: Vec<u32> = group.chunks(2).map(|t| { assert_eq!(t[0], 1, "shared_groups"); t[1] }).collect(); n.sort(); n.dedup(); assert_eq!(n.len(), 8, "shared_groups: {n:?}"); }
    // Which threads run together is up to the GPU, but the first of them and the sum of ones have to fit.
    let r = run(g, &all["groups_of_threads"], 8, 96, &input, &[]);
    for t in r.chunks(12) { assert_eq!(t[4], (t[8] & ((1 << (t[4].min(31))) - 1)).count_ones(), "groups_of_threads: {t:?}"); assert_eq!((t[6], t[2] == 1), (1, t[4] == 0), "groups_of_threads: {t:?}"); }
    let whole: Vec<u32> = (0..8).filter(|i| r[i * 12 + 2] == 1).map(|i| r[i * 12]).collect();
    assert_eq!(whole.iter().fold(0u32, |a, b| a.wrapping_add(*b)), input[..8].iter().fold(0u32, |a, b| a.wrapping_add(*b)), "groups_of_threads: sum");
}

const COLOR: vk::Format = vk::Format::R8G8B8A8_UNORM;
/// A picture with a different color at each point.
fn picture(size: u32, level: u32) -> Vec<u8> { (0..size * size).flat_map(|n| [n % size * 60, n / size * 60, level * 100 + 20, 255].map(|x| x as u8)).collect() }

fn textures(g: &mut Gpu, all: &HashMap<&str, Shader>) {
    use vk::ImageViewType as V;
    let t = g.image(V::TYPE_2D, COLOR, [4, 4, 1], 1, &[picture(4, 0), picture(2, 1)]).1;
    let (written, w) = g.image(V::TYPE_2D, vk::Format::R32G32B32A32_SFLOAT, [4, 4, 1], 1, &[]);
    let words = |v: Vec<u32>| v.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<u8>>();
    let layers = g.image(V::TYPE_2D_ARRAY, vk::Format::R32G32B32A32_UINT, [4, 4, 1], 3, &[words((0..192).collect())]).1;
    let solid = g.image(V::TYPE_3D, COLOR, [4, 4, 2], 1, &[[picture(4, 0), picture(4, 2)].concat()]).1;
    let depth = g.image(V::TYPE_2D, vk::Format::D32_SFLOAT, [4, 4, 1], 1, &[words((0..16).map(|n| (n as f32 / 16.0).to_bits()).collect())]).1;
    let cube = g.image(V::CUBE, COLOR, [2, 2, 1], 6, &[(0..6u8).flat_map(|n| [n * 40, 0, 0, 255].repeat(4)).collect()]).1;
    let (out, linear) = (g.put32(&[0; 16 * 48]), g.sampler(0x807b_ff00_0008_4a49, false));
    let things = Things { buffers: vec![(0, out)], textures: [(0, t), (1, w), (2, layers), (3, solid), (4, depth), (5, cube)].into(), samplers: [(0, linear)].into(), ..Default::default() };
    g.compute(&all["textures"], &things, [16, 1, 1], [1, 1, 1], [0; 3], &[]);
    let (r, w) = (g.get32(out, 16 * 48), g.read_image(written, vk::Format::R32G32B32A32_SFLOAT, 4, 16));
    for i in 0..16usize {
        let (x, y) = (i % 4, i / 4);
        let (u, v) = ((x as f32 + 0.5) / 4.0, (y as f32 + 0.5) / 4.0);
        let texel = [x as f32 * 60.0 / 255.0, y as f32 * 60.0 / 255.0, 20.0 / 255.0, 1.0];
        let small = |c: usize| move |x: i32, y: i32| [x, y][c] as f32 * 60.0 / 255.0;
        let check = |n: usize, want: [f32; 4]| for c in 0..4 { near(&format!("textures: {i}, number {n}, part {c}"), f(r[i * 48 + n * 4 + c]), want[c], 4e-3); };
        for n in 0..4 { check(n, texel); }
        check(4, [bilinear(&small(0), 2, u, v), bilinear(&small(1), 2, u, v), 120.0 / 255.0, 1.0]);
        check(5, std::array::from_fn(|c| (64 + i * 4 + c) as f32));
        check(6, [texel[0], texel[1], 220.0 / 255.0, 1.0]);
        for c in 0..4 { let green = f(r[i * 48 + 28 + c]) * 255.0 / 60.0; assert!((0..4).any(|n| (green - n as f32).abs() < 0.02) && ((green - y as f32).abs() < 1.02 || (green - y as f32).abs() > 2.98), "textures: gather gives {green} at {y}"); }
        check(8, [(i as f32 / 16.0 > 0.5) as u32 as f32, i as f32 / 16.0, x as f32 / 16.0, 0.0]);
        check(9, [(i % 3 * 2 + (i + 1) % 2) as f32 * 40.0 / 255.0, 0.0, 0.0, 1.0]);
        check(10, [4.0, 2.0, 2.0, 3.0]); check(11, [2.0, 2.0, 0.0, 0.0]);
        for (c, want) in [u, v, 0.25, 1.0].into_iter().enumerate() { let at = i * 16 + c * 4; near("textures: written", f32::from_le_bytes(w[at..at + 4].try_into().unwrap()), want, 1e-6); }
    }

    // Texture and sampler by their numbers in an argument buffer: the second one of each list.
    let (data, out) = (g.put32(&(0..64).map(|n| (n as f32).to_bits()).collect::<Vec<_>>()), g.put32(&[0; 64]));
    let near_one = g.sampler(0x807b_ff00_0008_0092, false);
    let a = g.put32(&[1, 0, 1, 0, data as u32, (data >> 32) as u32, 2.0f32.to_bits(), 0]);
    g.compute(&all["arguments"], &Things { buffers: vec![(0, out), (3, a)], listed: (vec![depth, t], vec![linear, near_one]), ..Default::default() }, [16, 1, 1], [1, 1, 1], [0; 3], &[]);
    // The coordinates are exactly between two points, so both can be right.
    for (n, x) in g.get32(out, 64).into_iter().enumerate() {
        let (i, rest) = (n / 4, (f(x) - n as f32 * 2.0) * 255.0);
        let of = |k: usize| [(k * 60) as f32, ((k + 3) % 4 * 60) as f32];
        let want = match n % 4 { 0 => of(i % 4), 1 => of(i / 4), 2 => [20.0; 2], _ => [255.0; 2] };
        assert!(want.iter().any(|w| (rest - w).abs() < 0.1), "arguments: {n}: {rest} instead of {want:?}");
    }
}

fn drawing(g: &mut Gpu, all: &HashMap<&str, Shader>) {
    use vk::{Format as F, ImageViewType as V};
    const SIZE: u32 = 256;
    let size = [SIZE, SIZE, 1];
    let at = |bytes: &[u8], x: u32, y: u32, c: usize| { let at = ((x + y * SIZE) * 4) as usize + c; u32::from_le_bytes(bytes[at * 4..at * 4 + 4].try_into().unwrap()) };
    let (color, c) = g.image(V::TYPE_2D, F::R32G32B32A32_SFLOAT, size, 1, &[]);
    let (deep, d) = g.image(V::TYPE_2D, F::D32_SFLOAT, size, 1, &[]);

    // One of the squares of `macbench gpu`: the one that starts in the middle.
    let t = g.image(V::TYPE_2D, COLOR, [4, 4, 1], 1, &[picture(4, 0)]).1;
    let nothing = Things::default();
    let things = Things { textures: [(0, t)].into(), ..Default::default() };
    for (vertex, fragment) in [("vs", "fs"), ("old_vs", "old_fs")] {
        g.draw(&Drawing { vertex: (&all[vertex], &nothing), fragment: (&all[fragment], &things), topology: vk::PrimitiveTopology::TRIANGLE_STRIP, attributes: &[], stride: 0, vertices: 0, count: 4, instances: 5050..5051, targets: &[(F::R32G32B32A32_SFLOAT, c)], depth: d, size: SIZE });
        let (r, z) = (g.read_image(color, F::R32G32B32A32_SFLOAT, SIZE, 16), g.read_image(deep, F::D32_SFLOAT, SIZE, 4));
        let mut inside = 0;
        for y in 0..SIZE { for x in 0..SIZE {
            let (u, v) = (((x as f32 + 0.5) / 128.0 - 1.0) * 10.0, (1.0 - (y as f32 + 0.5) / 128.0) * 10.0);
            let got: [f32; 4] = std::array::from_fn(|c| f(at(&r, x, y, c)));
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) { assert_eq!(got, [0.0; 4], "{vertex}, {fragment}: something at {x} {y}"); continue; }
            inside += 1;
            let i = 5050.0f32;
            let want = [(i * 0.37).fract() * bilinear(&|x, _| x as f32 * 60.0 / 255.0, 4, u, v), (i * 0.71).fract() * bilinear(&|_, y| y as f32 * 60.0 / 255.0, 4, u, v), 10.0 / 255.0, 0.5];
            for c in 0..4 { near(&format!("{vertex}, {fragment}: {x} {y}, part {c}"), got[c], want[c], 6e-3); }
            near(&format!("{vertex}, {fragment}: depth"), f32::from_le_bytes(z[((x + y * SIZE) * 4) as usize..][..4].try_into().unwrap()), 0.505, 1e-5);
        } }
        assert_eq!(inside, 13 * 13, "{vertex}, {fragment}: the square's size");
    }

    // Two triangles over everything, moved to the right by the matrix, with the second one the other way round.
    let mut points = Vec::new();
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0f32)] { points.extend([x, y, 0.0, 1.0f32].map(f32::to_bits)); points.extend([7, 8, 9]); points.push(0); points.extend([(x * 0.5 + 0.5).to_bits(), (0.5 - y * 0.5).to_bits()]); }
    let vertices = g.put32(&points);
    let matrix = g.put32(&[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.25, 0.0, 0.0, 1.0f32].map(f32::to_bits));
    let (numbers, n) = g.image(V::TYPE_2D, F::R32G32B32A32_UINT, size, 1, &[]);
    let place = Things { buffers: vec![(1, matrix)], ..Default::default() };
    let attributes = [(0, F::R32G32B32A32_SFLOAT, 0), (1, F::R32G32B32_UINT, 16), (3, F::R32G32_SFLOAT, 32)];
    let draw = Drawing { vertex: (&all["placed"], &place), fragment: (&all["split"], &nothing), topology: vk::PrimitiveTopology::TRIANGLE_LIST, attributes: &attributes, stride: 40, vertices, count: 6, instances: 0..1, targets: &[(F::R32G32B32A32_SFLOAT, c), (F::R32G32B32A32_UINT, n)], depth: d, size: SIZE };
    g.draw(&draw);
    let (r, k, z) = (g.read_image(color, F::R32G32B32A32_SFLOAT, SIZE, 16), g.read_image(numbers, F::R32G32B32A32_UINT, SIZE, 16), g.read_image(deep, F::D32_SFLOAT, SIZE, 4));
    let mut left = 0;
    for y in 0..SIZE { for x in 0..SIZE {
        // In the drawing's own coordinates, before the matrix.
        let (px, py) = ((x as f32 + 0.5) / 128.0 - 1.0 - 0.25, 1.0 - (y as f32 + 0.5) / 128.0);
        let (u, v) = (px * 0.5 + 0.5, 0.5 - py * 0.5);
        let got: [f32; 4] = std::array::from_fn(|c| f(at(&r, x, y, c)));
        if px < -0.75 || u > 0.5 && v > 0.5 { assert_eq!(got, [0.0; 4], "placed, split: something at {x} {y}"); continue; }
        for (c, want) in [x as f32 + 0.5, y as f32 + 0.5, px * 0.5 + 0.5, u].into_iter().enumerate() { near(&format!("placed, split: {x} {y}, part {c}"), got[c], want, 2e-3); }
        near("placed, split: depth", f32::from_le_bytes(z[((x + y * SIZE) * 4) as usize..][..4].try_into().unwrap()), u, 1e-4);
        let second = px + py > 0.0;
        if (px + py).abs() > 0.02 { assert_eq!(std::array::from_fn::<u32, 4, _>(|c| at(&k, x, y, c)), [8 + second as u32, second as u32, 9, 11], "placed, split: {x} {y}"); }
        if u < 0.5 { left += 1; }
    } }
    // The same without colors. This one counts what is on the left, also where the other one left points out.
    let count = g.put32(&[0]);
    let counts = Things { buffers: vec![(0, count)], ..Default::default() };
    g.draw(&Drawing { fragment: (&all["only_depth"], &counts), targets: &[], ..draw });
    assert_eq!(g.get32(count, 1), [left], "only_depth");
}
