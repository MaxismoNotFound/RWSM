//! The renderer with orders as macOS's driver writes them, but without a Mac: memory and objects are made here. Runs on every GPU of this PC and compares with pixels that are worked out on the processor.
use rwsm_gpu::render::{Mac, Renderer};
use rwsm_gpu::state::{words, Object};
use rwsm_gpu::vulkan::{Vulkan, Window, MISTAKES};
use rwsm_gpu::work::{Use, Work};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const PAGE: usize = 4096;
const SIZE: usize = 64 << 20;
macro_rules! shader { ($n:literal) => { include_bytes!(concat!("shaders/", $n, ".metallib")) } }

/// A Mac with flat memory: a task's address is the place in it. `scattered`: it says that its memory lies in many small parts. `windows`: what was mapped.
struct Fake { scattered: bool, windows: RefCell<Vec<usize>>, base: *mut u8, next: Cell<usize>, objects: RefCell<HashMap<(u32, u32), Object>>, fixed: RefCell<Vec<usize>>, last: Cell<u32> }
impl Fake {
    fn new(scattered: bool) -> Fake { Fake { scattered, windows: Default::default(), base: unsafe { std::alloc::alloc_zeroed(std::alloc::Layout::from_size_align(SIZE, PAGE).unwrap()) }, next: Cell::new(PAGE), objects: Default::default(), fixed: Default::default(), last: Cell::new(0) } }
    fn room(&self, len: usize) -> usize { let at = self.next.get(); self.next.set(at + len.next_multiple_of(PAGE).max(PAGE)); assert!(self.next.get() <= SIZE); at }
    fn put(&self, at: usize, b: &[u8]) { assert!(at + b.len() <= SIZE); unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), self.base.add(at), b.len()); } }
    fn get(&self, at: usize, len: usize) -> Vec<u8> { assert!(at + len <= SIZE); unsafe { std::slice::from_raw_parts(self.base.add(at), len) }.to_vec() }
    fn get32(&self, at: usize, count: usize) -> Vec<u32> { words(&self.get(at, count * 4)).collect() }
    fn getf(&self, at: usize, count: usize) -> Vec<f32> { self.get32(at, count).into_iter().map(f32::from_bits).collect() }
    fn add_to(&self, task: u32, kind: u8, w: &[u32]) -> u32 { let n = self.last.get() + 1; self.last.set(n); self.objects.borrow_mut().insert((task, n), Object { kind, about: bytes(w) }); n }
    fn add(&self, kind: u8, w: &[u32]) -> u32 { self.add_to(1, kind, w) }
    /// Object, address.
    fn buffer(&self, b: &[u8]) -> (u32, usize) { let at = self.room(b.len()); self.put(at, b); (self.add(1, &[b.len().next_multiple_of(PAGE) as u32, 0, (at / PAGE) as u32, 0]), at) }
    fn floats(&self, f: &[f32]) -> (u32, usize) { self.buffer(&bytes(&f.iter().map(|f| f.to_bits()).collect::<Vec<_>>())) }
    fn private(&self, len: u32) -> u32 { self.add(1, &[len, 0, 1, 1]) }
    fn texture(&self, t: Tex) -> (u32, usize) {
        let (mut each, mut end) = (vec![], 0);
        for l in 0..t.levels { let s = t.size.map(|s| (s >> l).max(1)); let line = s[0].div_ceil(t.block) * t.bytes; let len = line * s[1].div_ceil(t.block) * s[2]; each.extend([end, 0, len, 0, line, 0, s[0], s[1], s[2]]); end += len; }
        let sides = if t.kind == 5 || t.kind == 6 { 6 } else { 1 };
        let len = ((end * t.layers * sides) as usize).next_multiple_of(PAGE);
        let at = if t.private { PAGE } else { self.room(len) };
        let mut w = vec![len as u32, 0, (at / PAGE) as u32, t.levels | (t.layers * sides) << 16, 0, 0, end, 0, 0x01010101];
        w.extend(each); w.extend([1, 0x2c, 0]); w.extend(t.record());
        (self.add(2, &w), at)
    }
    fn state(&self, what: u32, content: &[u32]) -> u32 { let mut w = vec![what, content.len() as u32 * 4 + 12, 0]; w.extend(content); self.add(7, &w) }
    fn shader(&self, b: &[u8]) -> u32 { let at = self.room(b.len()); self.put(at, b); self.add(6, &[at as u32, 0, b.len() as u32]) }
    fn pipeline(&self, what: u32, about: &[Field]) -> u32 { let mut b = vec![0; 4]; write(&mut b, about); b.resize(b.len().next_multiple_of(4), 0); let len = b.len() as u32 - 4; b[..4].copy_from_slice(&len.to_le_bytes()); self.state(what, &words(&b).collect::<Vec<_>>()) }
}
fn bytes(w: &[u32]) -> Vec<u8> { w.iter().flat_map(|w| w.to_le_bytes()).collect() }

#[derive(Clone, Copy)]
struct Tex { kind: u32, format: u32, usage: u32, size: [u32; 3], levels: u32, samples: u32, layers: u32, private: bool, bytes: u32, block: u32 }
impl Tex { fn record(&self) -> [u32; 8] { [self.kind | self.usage << 8 | self.format << 16, self.size[0], self.size[1], self.size[2], self.levels | self.samples << 16, self.layers | if self.private { 0x200000 } else { 0x100000 }, 0, 0] } }
fn flat(format: u32, bytes: u32, w: u32, h: u32) -> Tex { Tex { kind: 2, format, usage: 7, size: [w, h, 1], levels: 1, samples: 1, layers: 1, private: false, bytes, block: 1 } }

/// A field of a pipeline's structure.
enum Field { Is(u8, u32), In(u8, Vec<Field>), List(u8, Vec<Vec<Field>>) }
use Field::*;
fn write(b: &mut Vec<u8>, fields: &[Field]) {
    let start = b.len();
    b.push(fields.len() as u8);
    for f in fields { let (n, v) = match f { Is(n, v) => (*n, *v), In(n, _) | List(n, _) => (*n, 0) }; b.extend([n, 4]); b.extend(v.to_le_bytes()); }
    for (i, f) in fields.iter().enumerate() {
        if matches!(f, Is(..)) { continue; }
        b.resize((b.len() - 4).next_multiple_of(4) + 4, 0);
        let at = b.len();
        b[start + 3 + i * 6..start + 7 + i * 6].copy_from_slice(&((at - start) as u32).to_le_bytes());
        match f {
            In(_, f) => write(b, f),
            List(_, l) => { b.extend((l.len() as u32).to_le_bytes()); b.resize(b.len() + l.len() * 4, 0); for (n, f) in l.iter().enumerate() { b.resize((b.len() - at).next_multiple_of(4) + at, 0); let to = (b.len() - at) as u32; b[at + 4 + n * 4..at + 8 + n * 4].copy_from_slice(&to.to_le_bytes()); write(b, f); } }
            Is(..) => {}
        }
    }
}

impl Mac for Fake {
    fn list(&self, task: u32) -> Vec<(u32, u64)> { (0..=self.last.get()).map(|n| self.objects.borrow().get(&(task, n)).map_or((0, 0), |o| (o.kind as u32 | (o.about.len() as u32) << 8, n as u64))).collect() }
    fn object(&self, task: u32, n: u32) -> Option<Object> { self.objects.borrow().get(&(task, n)).cloned() }
    fn read(&self, _: u32, at: u64, len: u64) -> Option<Vec<u8>> { (at.checked_add(len)? <= SIZE as u64).then(|| self.get(at as usize, len as usize)) }
    fn parts(&self, _: u32, at: u64, len: u64) -> Option<Vec<(u64, u64)>> {
        if at.checked_add(len)? > SIZE as u64 || self.fixed.borrow().contains(&(at as usize)) { return None; }
        let each = if self.scattered { 52 } else { len.max(1) };
        Some((0..len.div_ceil(each)).map(|n| (at + n * each, each.min(len - n * each))).collect())
    }
    fn window(&self, _: u32, at: u64, len: u64) -> Option<Window> { self.windows.borrow_mut().push(at as usize); (len > 0 && at % 4096 == 0 && len % 4096 == 0 && at.checked_add(len)? <= SIZE as u64).then(|| Window { at: unsafe { self.base.add(at as usize) }, len, writable: !self.fixed.borrow().contains(&(at as usize)), keep: Box::new(()) }) }
}

/// Commands of a pass.
#[derive(Clone)]
struct Pass(Vec<u32>);
impl Pass {
    fn new(kind: u32) -> Pass { Pass(vec![0, kind]) }
    fn add(mut self, what: u32, c: &[u32]) -> Pass { self.0.extend([what, c.len() as u32 * 4 + 8]); self.0.extend(c); self }
    /// `targets`: slot, texture, resolve texture, load, store, colour.
    fn draw(targets: &[(usize, u32, u32, u32, u32, [f64; 4])], depth: Option<(u32, u32, f64)>, counted: u32) -> Pass {
        let mut w = [0u32; 146];
        for &(n, t, r, load, store, clear) in targets { let w = &mut w[19 + n * 15..]; (w[0], w[1], w[5]) = (t, r, load | store << 16); for (i, c) in clear.iter().enumerate() { let c = c.to_bits(); (w[7 + i * 2], w[8 + i * 2]) = (c as u32, (c >> 32) as u32); } }
        if let Some((t, load, clear)) = depth { let c = clear.to_bits(); (w[0], w[5], w[7], w[8]) = (t, load | 1 << 16, c as u32, (c >> 32) as u32); }
        w[139] = counted;
        Pass::new(0).add(0x1a, &w)
    }
}

struct Lab { mac: Fake, r: Renderer, log: Arc<Mutex<Vec<String>>> }
impl Lab {
    fn new(v: &Arc<Vulkan>, scattered: bool) -> Lab { let log = Arc::new(Mutex::new(vec![])); let l = log.clone(); Lab { mac: Fake::new(scattered), r: Renderer::new(v.clone(), None, Box::new(move |t| l.lock().unwrap().push(t.into()))).unwrap(), log } }
    fn order(&self, task: u32, changed: &[u32], passes: &[Pass]) -> Vec<u32> {
        let mut w = vec![task, changed.len() as u32, passes.len() as u32];
        for &c in changed { w.extend([c, 1, 0, 0, 0, 0]); }
        for p in passes { let mut p = p.0.clone(); p[0] = p.len() as u32 * 4; let at = self.mac.room(p.len() * 4); self.mac.put(at, &bytes(&p)); w.extend([at as u32, 0, p.len() as u32 * 4, 0]); }
        w
    }
    fn run(&mut self, task: u32, changed: &[u32], passes: &[Pass]) { let w = self.order(task, changed, passes); self.r.work(&self.mac, &Work::read(&w).unwrap()); self.wait(); }
    fn wait(&mut self) { self.r.send(); self.r.ticket().wait(&|at, b| self.mac.put(at as usize, b)); }
    /// Nothing was refused and Vulkan has nothing to say.
    fn fine(&self) { assert_eq!(*self.log.lock().unwrap(), [""; 0]); quiet(); }
    /// What the GPU drew, in the Mac's memory.
    fn show(&mut self, n: u32) { self.r.show(&self.mac, 1, &[n]); self.wait(); }
}
#[track_caller]
fn quiet() { let m = std::mem::take(&mut *MISTAKES.lock().unwrap()); assert!(m.is_empty(), "{}", m[..m.len().min(5)].join("\n\n")); }

/// One test after the other: Vulkan's mistakes are kept in one place.
static ALONE: Mutex<()> = Mutex::new(());
fn each(what: impl Fn(&mut Lab)) {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    MISTAKES.lock().unwrap().clear();
    if std::env::var_os("RWSM_VULKAN_CHECK").is_none() { std::env::set_var("RWSM_VULKAN_CHECK", "1"); }
    // A renderer needs a device of its own.
    for scattered in [false, true] {
        let (all, why) = Vulkan::all();
        for w in why { println!("{w}"); }
        for v in all { eprintln!("  {}, scattered: {scattered}", v.name); what(&mut Lab::new(&v, scattered)); }
    }
    quiet();
}

/// Corners for `placed`: position, place on the texture, numbers.
fn corners(m: &Fake, c: &[[f32; 2]]) -> u32 { m.floats(&c.iter().enumerate().flat_map(|(n, p)| [p[0], p[1], 0.0, 1.0, [0.0, 0.4, 0.0][n % 3], 0.25, f32::from_bits(7), 0.0]).collect::<Vec<_>>()).0 }
/// The pipeline of `placed` and `split`: one target for floats, one for whole numbers.
fn placed(m: &Fake, more: Vec<Field>) -> u32 {
    let (v, f) = (m.shader(shader!("placed")), m.shader(shader!("split")));
    let layout = vec![List(0, vec![vec![Is(0, 0), Is(1, 31)], vec![Is(0, 3), Is(1, 29), Is(2, 16)], vec![Is(0, 1), Is(1, 3), Is(2, 24)]]), List(1, vec![vec![Is(3, 32)]])];
    let mut all = vec![Is(1, v), Is(2, f), In(3, layout), List(8, vec![vec![Is(1, 125)], vec![Is(0, 1), Is(1, 123)]])];
    all.extend(more);
    m.pipeline(0xe, &all)
}
/// `vs` and `fs`: a square of 0.1 at a place that depends on the instance, coloured by a texture.
fn square(m: &Fake, more: Vec<Field>) -> u32 { let (v, f) = (m.shader(shader!("vs")), m.shader(shader!("fs"))); let mut all = vec![Is(1, v), Is(2, f)]; all.extend(more); m.pipeline(0xe, &all) }
const ONE: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// The first step of a pass: triangle, its place on the screen, which side is the front, depth. The shader hands on where it draws.
#[test]
fn draws_a_triangle() {
    each(|l| {
        const N: usize = 64;
        let m = &l.mac;
        let (a, at) = m.texture(flat(125, 16, N as u32, N as u32));
        let (b, bt) = m.texture(flat(123, 16, N as u32, N as u32));
        let (z, _) = m.texture(Tex { private: true, usage: 5, ..flat(252, 4, N as u32, N as u32) });
        let (out, zt) = m.buffer(&[0; N * N * 4]);
        // Up on the left, right, and down on the left: an upside down picture can't look the same.
        let c = [[-0.7f32, 0.9], [0.8, 0.3], [-0.5, -0.2]];
        let (corners, one, p) = (corners(m, &c), m.floats(&ONE).0, placed(m, vec![Is(9, 252)]));
        let depth = m.state(4, &[1 | 8, 7, u32::MAX, u32::MAX, 7, u32::MAX, u32::MAX]);
        let pass = |front: u32, cull: u32| Pass::draw(&[(0, a, 0, 2, 1, [0.5, 0.25, -1.0, 2.0]), (1, b, 0, 2, 1, [7.0; 4])], Some((z, 2, 0.75)), 0).add(0x74, &[p]).add(0x68, &[depth]).add(0x73, &[front, 0]).add(0x6b, &[cull, 0]).add(0x7d, &[0, 2, corners, 0, 0, one, 0, 0]).add(0x01, &[3, 3 << 16]);
        let copy = Pass::new(2).add(0x12e, &[z, out, 0, 0, 0, 0, 0, 0, N as u32, 0, N as u32, 0, 1, 0, 0, 0, N as u32 * 4, 0, 0, 0, 0, 0]);
        let screen = c.map(|c| [(c[0] + 1.0) / 2.0 * N as f32, (1.0 - c[1]) / 2.0 * N as f32]);
        let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        // Seen on the screen these corners go around clockwise, which is Metal's front unless it is told otherwise. Cull 1: the front, 2: the back.
        for (front, cull, there, is_front) in [(0, 0, true, 1), (1, 0, true, 0), (0, 2, true, 1), (0, 1, false, 0), (1, 1, true, 0), (1, 2, false, 0)] {
            l.run(1, &[], &[pass(front, cull), copy.clone()]);
            l.show(a); l.show(b);
            let (color, whole, deep) = (l.mac.getf(at, N * N * 4), l.mac.get32(bt, N * N * 4), l.mac.getf(zt, N * N));
            let mut drawn = 0;
            for y in 0..N { for x in 0..N {
                let (i, q) = (y * N + x, [x as f32 + 0.5, y as f32 + 0.5]);
                let e = [edge(screen[0], screen[1], q), edge(screen[1], screen[2], q), edge(screen[2], screen[0], q)];
                if e.iter().any(|e| e.abs() < 1e-3) { continue; }
                let (inside, u) = (e.iter().all(|&e| e > 0.0) && there, 0.4 * e[2] / (e[0] + e[1] + e[2]));
                // The first clip distance cuts at x = -0.75.
                if inside { drawn += 1; assert_eq!((color[i * 4], color[i * 4 + 1], whole[i * 4 + 1]), (q[0], q[1], is_front), "{x} {y}"); assert!((deep[i] - u).abs() < 1e-3, "{x} {y}: {} {u}", deep[i]); }
                else { assert_eq!((&color[i * 4..i * 4 + 4], whole[i * 4], deep[i]), (&[0.5, 0.25, -1.0, 2.0][..], 7, 0.75), "{x} {y}, front {front}, cull {cull}"); }
            } }
            assert!((drawn > 500) == there, "{drawn}");
        }
        l.fine();
    });
}

/// What the shader writes has to arrive in the order of the format, and a texture has to give it back; blending, load and store, scissor, viewport.
#[test]
fn keeps_the_order_of_colours() {
    each(|l| {
        let m = &l.mac;
        let white = m.texture(flat(70, 4, 2, 2));
        m.put(white.1, &[255; 16]);
        let alpha = m.texture(flat(1, 1, 2, 2));
        m.put(alpha.1, &[128; 4]);
        // Instance 5050: colour fract(1868.5), fract(3585.5), 0.5, 0.5, and the square starts in the middle and goes up to the right.
        let color = [(5050.0f32 * 0.37).fract(), (5050.0f32 * 0.71).fract(), 0.5, 0.5].map(|c| c * 255.0);
        for (format, order, texture) in [(70, [0, 1, 2, 3], white.0), (80, [2, 1, 0, 3], white.0), (70, [0, 1, 2, 3], alpha.0)] {
            let m = &l.mac;
            let (t, at) = m.texture(flat(format, 4, 40, 40));
            let p = square(m, vec![List(8, vec![vec![Is(1, format)]])]);
            let draw = |p: u32| Pass::draw(&[(0, t, 0, 2, 1, [1.0, 0.0, 0.0, 1.0])], None, 0).add(0x74, &[p]).add(0x72, &[0, 1, texture]).add(0x05, &[4 << 16, 1 | 5050 << 16, 4]);
            l.run(1, &[], &[draw(p)]);
            l.show(t);
            let got = |l: &Lab, x: usize, y: usize| l.mac.get(at + (y * 40 + x) * 4, 4);
            let want: Vec<f32> = order.iter().map(|&n| if texture == alpha.0 { if n == 3 { 64.0 } else { 0.0 } } else { color[n] }).collect();
            for (g, w) in got(l, 20, 19).iter().zip(&want) { assert!((*g as f32 - w).abs() <= 1.0, "format {format}: {:?} instead of {want:?}", got(l, 20, 19)); }
            assert_eq!((got(l, 20, 20), got(l, 19, 19)), (order.map(|n| [255, 0, 0, 255][n]).to_vec(), order.map(|n| [255, 0, 0, 255][n]).to_vec()));   // it goes up, not down
        }
        // Load keeps what is there, blending adds, the scissor cuts, the write mask leaves alpha alone.
        let m = &l.mac;
        let (t, at) = m.texture(flat(70, 4, 40, 40));
        m.put(at, &[10; 6400]);
        let p = square(m, vec![List(8, vec![vec![Is(1, 70), Is(2, 1), Is(4, 1), Is(9, 0xe)]])]);
        let mut view = vec![]; for v in [-380.0f64, -380.0, 800.0, 800.0, 0.0, 1.0] { view.extend([v.to_bits() as u32, (v.to_bits() >> 32) as u32]); }
        l.run(1, &[], &[Pass::draw(&[(0, t, 0, 1, 1, [0.0; 4])], None, 0).add(0x74, &[p]).add(0x72, &[0, 1, white.0]).add(0x82, &view).add(0x75, &[22, 0, 0, 0, 9, 0, 1000, 0]).add(0x05, &[4 << 16, 1 | 5050 << 16, 4])]);
        l.show(t);
        for (x, y, there) in [(22, 5, true), (30, 19, true), (31, 5, false), (21, 5, false), (25, 21, false)] { let g = l.mac.get(at + (y * 40 + x) * 4, 4); if there { assert!((g[2] as i32 - 138).abs() <= 1 && g[3] == 10, "{x} {y}: {g:?}"); } else { assert_eq!(g, [10; 4], "{x} {y}"); } }
        l.fine();
    });
}

/// Depth compares, several samples become one, visible pixels are counted, a pass goes on in the next piece and the next order.
#[test]
fn does_long_passes() {
    each(|l| {
        let m = &l.mac;
        let white = m.texture(flat(70, 4, 1, 1));
        m.put(white.1, &[255; 4]);
        let four = m.texture(Tex { kind: 4, samples: 4, private: true, usage: 4, ..flat(70, 4, 41, 41) }).0;
        let deep = m.texture(Tex { kind: 4, samples: 4, private: true, usage: 4, ..flat(260, 8, 41, 41) }).0;
        let (one, at) = m.texture(flat(70, 4, 41, 41));
        let (count, counted) = m.buffer(&[0xff; 64]);
        let p = square(m, vec![Is(4, 4), Is(9, 260), List(8, vec![vec![Is(1, 70)]])]);
        let (less, always) = (m.state(4, &[1 | 8, 7, u32::MAX, u32::MAX, 7, u32::MAX, u32::MAX]), m.state(4, &[7, 7, u32::MAX, u32::MAX, 7, u32::MAX, u32::MAX]));
        let draw = |p: Pass, n: u32| p.add(0x05, &[4 << 16, 1 | n << 16, 4]);
        // The square is at (0, 0) to (0.1, 0.1) of 41 pixels: it covers half of the pixels at its left and lower side.
        let start = Pass::draw(&[(0, four, one, 2, 2, [0.0, 0.0, 0.0, 1.0])], Some((deep, 2, 0.505)), count).add(0x74, &[p]).add(0x72, &[0, 1, white.0]).add(0x68, &[less]).add(0x84, &[8, 0, 2, 0]);
        let mut first = draw(start, 5050);   // equal depth: 0.505 isn't less than 0.505
        first.0[1] = 0x10000;
        let mut second = draw(Pass::new(0).add(0x68, &[always]).add(0x84, &[16, 0, 2, 0]), 5050);
        second.0[1] = 0x100;
        let short = Pass::new(0).add(0x01, &[3]);
        l.run(1, &[], &[first]);
        l.run(1, &[], &[second]);
        l.show(one);
        let g = |x: usize, y: usize| l.mac.get(at + (y * 41 + x) * 4, 4);
        assert!((g(21, 19)[2] as i32 - 128).abs() <= 1 && (g(20, 19)[2] as i32 - 64).abs() <= 1 && g(18, 19)[2] == 0 && g(21, 22)[2] == 0, "{:?} {:?} {:?} {:?}", g(21, 19), g(20, 19), g(18, 19), g(21, 22));
        let n = l.mac.get32(counted, 6);
        assert!(n[0] == u32::MAX && n[2..4] == [0, 0] && (14..=20).contains(&n[4]) && n[5] == 0, "{n:x?}");
        l.fine();
        l.run(1, &[], &[short]);
        assert_eq!(l.log.lock().unwrap().len(), 1);
    });
}

/// Every way to copy, with parts, slices, levels and blocks, in the Mac's memory and in the GPU's own.
#[test]
fn copies() {
    each(|l| {
        let data: Vec<u8> = (0..65536u32).map(|n| (n * 7 + n / 251) as u8).collect();
        let m = &l.mac;
        let ((from, _), private, (to, tt)) = (m.buffer(&data), m.private(65536), m.buffer(&[0; 65536]));
        let blit = || Pass::new(2);
        l.run(1, &[], &[blit().add(0x12d, &[from, private, 3, 0, 9, 0, 1001, 0]).add(0x12d, &[private, to, 0, 0, 0, 0, 2048, 0]).add(0x132, &[to, 4097, 0, 6, 0, 0x5a]).add(0x132, &[to, 8193, 0, 1, 0, 0x5b])]);
        let got = l.mac.get(tt, 12288);
        assert_eq!((&got[..9], &got[9..1010], &got[1010..2048]), (&[0; 9][..], &data[3..1004], &[0; 1038][..]));   // its own memory starts empty
        assert_eq!((&got[4096..4104], &got[8192..8196]), (&[0, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0][..], &[0, 0x5b, 0, 0][..]));
        // Into slice 1, level 1 of the GPU's own array, from there into another one, and back: 5 x 3 pixels at (2, 1).
        let own = Tex { kind: 3, layers: 3, levels: 3, private: true, ..flat(70, 4, 16, 16) };
        let (a, b) = (l.mac.texture(own).0, l.mac.texture(own).0);
        let size = [5, 0, 3, 0, 1, 0];
        let put = |t: u32| { let mut w = vec![from, t, 16, 0, 64, 0, 0, 0]; w.extend(size); w.extend([2, 0, 1, 0, 0, 0, 1 | 1 << 16, 0]); w };
        let mut across = vec![a, b, 2, 0, 1, 0, 0, 0]; across.extend(size); across.extend([1, 0, 4, 0, 0, 0, 1 | 1 << 16, 2 | 1 << 16]);
        let mut back = vec![b, to, 0, 0, 0, 0, 0, 0, 8, 0, 8, 0, 1, 0]; back.extend([0, 0, 32, 0, 0, 0, 2 | 1 << 16, 0]);
        l.run(1, &[], &[blit().add(0x12c, &put(a)).add(0x12f, &across).add(0x12e, &back)]);
        let got = l.mac.get(tt, 256);
        for y in 0..8 { for x in 0..8 { let inside = (1..6).contains(&x) && (4..7).contains(&y); let i = (y * 8 + x) * 4; assert_eq!(got[i..i + 4], if inside { let s = 16 + (y - 4) * 64 + (x - 1) * 4; data[s..s + 4].to_vec() } else { vec![0; 4] }, "{x} {y}"); } }
        // Whole slices, mipmaps, blocks. A texture of the Mac's comes over by itself, and only when macOS says that it has changed.
        let m = &l.mac;
        let (c, ct) = m.texture(Tex { levels: 3, ..flat(70, 4, 16, 16) });
        m.put(ct, &[200; 1024]);
        let (blocks, bt) = m.texture(Tex { levels: 2, block: 4, usage: 1, ..flat(130, 8, 8, 8) });
        m.put(bt, &data[..40]);
        let mut whole = vec![b, to, 0, 0, 0, 0, 0, 0, 16, 0, 16, 0, 1, 0]; whole.extend([0, 0, 64, 0, 0, 0, 0, 0]);
        let mut last = vec![c, to, 0, 0, 0, 0, 0, 0, 4, 0, 4, 0, 1, 0]; last.extend([1024, 0, 16, 0, 0, 0, 2 << 16, 0]);
        let mut block = vec![blocks, to, 0, 0, 0, 0, 0, 0, 4, 0, 4, 0, 1, 0]; block.extend([2048, 0, 8, 0, 0, 0, 1 << 16, 0]);
        let all = blit().add(0x133, &[c]).add(0x13e, &[c, b, 0, 0, 1 | 1 << 16]).add(0x12e, &whole).add(0x12e, &last).add(0x12e, &block);
        l.run(1, &[], &[all.clone()]);
        assert!(l.mac.get(tt, 1088).iter().all(|&b| b == 200));
        assert_eq!(l.mac.get(tt + 2048, 8), data[32..40]);
        l.mac.put(ct, &[100; 1024]);
        l.run(1, &[], &[all.clone()]);
        assert_eq!(l.mac.get(tt, 1)[0], 200);
        l.run(1, &[c], &[all]);
        assert!(l.mac.get(tt, 1088).iter().all(|&b| b == 100));
        // The mipmaps are the GPU's until the Mac asks.
        assert_eq!(l.mac.get(ct + 1024, 4), [0; 4]);
        l.show(c);
        assert_eq!(l.mac.get(ct + 1024, 4), [100; 4]);
        l.fine();
    });
}

/// Metal's managed buffers: the GPU has its own copy, renewed when macOS says so and brought back when it asks.
#[test]
fn renews_managed_buffers() {
    each(|l| {
        let m = &l.mac;
        let (at, back, (to, tt)) = (m.room(PAGE), m.room(PAGE), m.buffer(&[0; PAGE]));
        let managed = |at: usize| m.add(1, &[PAGE as u32, 0, (at / PAGE) as u32, 1]);
        let (from, into) = (managed(at), managed(back));
        let copy = |from, to| Pass::new(2).add(0x12d, &[from, to, 0, 0, 0, 0, PAGE as u32, 0]);
        for (byte, changed, seen) in [(1, true, 1), (2, true, 2), (3, false, 2)] {
            l.mac.put(at, &[byte; PAGE]);
            l.run(1, &[from][..changed as usize], &[copy(from, to)]);
            assert_eq!(l.mac.get(tt, PAGE), [seen; PAGE]);
        }
        l.run(1, &[], &[copy(from, into)]);
        assert_eq!(l.mac.get(back, PAGE), [0; PAGE]);
        l.r.work(&l.mac, &Work { task: 1, uses: vec![Use { object: into, changed: false, written: false, wanted: true }], pieces: vec![] }); l.wait();
        assert_eq!(l.mac.get(back, PAGE), [2; PAGE]);
        l.fine();
    });
}

/// Pieces of work go to the GPU together, and each still sees what the one before wrote.
#[test]
fn bundles_work() {
    each(|l| {
        let (b, at) = l.mac.buffer(&bytes(&[7; 1024]));
        l.mac.put(at + 4, &[0; 4092]);
        for n in 0..100 {
            let w = l.order(1, &[], &[Pass::new(2).add(0x12d, &[b, b, n * 16, 0, n * 16 + 16, 0, 4, 0])]);
            l.r.work(&l.mac, &Work::read(&w).unwrap());
        }
        l.wait();
        assert_eq!((1..=100).map(|n| l.mac.get32(at + n * 16, 1)[0]).collect::<Vec<_>>(), [7; 100]);
        l.fine();
    });
}

/// Uneven groups, the number of groups from a buffer, all kinds of textures, empty slots, buffers in the Mac's memory that the GPU may only read.
#[test]
fn computes() {
    each(|l| {
        let m = &l.mac;
        let ((out, at), p) = (m.buffer(&[0; 65536]), m.shader(shader!("positions")));
        let p = m.pipeline(0xb, &[Is(0, p)]);
        let start = || Pass::new(1).add(0xd0, &[p]).add(0xcb, &[0, 1, out, 0, 0]);
        l.run(1, &[], &[start().add(0xca, &[13, 0, 7, 0, 3, 0, 4, 0, 4, 0, 2, 0])]);
        let g = l.mac.get32(at, 13 * 7 * 3 * 4);
        for z in 0..3u32 { for y in 0..7u32 { for x in 0..13u32 {
            let o = &g[((x + y * 13 + z * 91) * 4) as usize..];
            let (inner, wide) = ([x % 4, y % 4, z % 2], [if x == 12 { 1 } else { 4 }, if y >= 4 { 3 } else { 4 }]);
            assert_eq!(o[..3], [x | y << 8 | z << 16 | (inner[0] + inner[1] * wide[0] + inner[2] * wide[0] * wide[1]) << 24, inner[0] | inner[1] << 8 | inner[2] << 16, x / 4 | (y / 4) << 8 | (z / 2) << 16], "{x} {y} {z}");
            assert_eq!(o[3] >> 16, 4 | 2 << 8);
        } } }
        // From a buffer: the size of the whole grid isn't there, so all lines land on the first.
        let m = &l.mac;
        let told = m.buffer(&bytes(&[0, 3, 1, 1])).0;
        m.put(at, &[0; 4096]);
        l.run(1, &[], &[start().add(0xc9, &[8, 0, 1, 0, 1, 0, 4, 0, told])]);
        let g = l.mac.get32(at, 100);
        assert!((0..24).all(|x| g[x * 4] & 0xff == x as u32 && g[x * 4 + 3] >> 16 == 3 | 1 << 8) && g[96] == 0, "{:x?}", &g[..100]);
        // `textures`, with a texture of each kind.
        let m = &l.mac;
        let put = |t: Tex, f: &dyn Fn(usize) -> f32| { let (n, at) = m.texture(t); let len = (t.size.iter().product::<u32>() * t.layers * if t.kind == 5 { 6 } else { 1 }) as usize; m.put(at, &(0..len * t.bytes as usize / 4).flat_map(|i| if t.format == 123 { (i as u32).to_le_bytes() } else { f(i).to_le_bytes() }).collect::<Vec<_>>()); n };
        let kinds = [put(flat(125, 16, 4, 4), &|i| i as f32), m.texture(flat(125, 16, 4, 4)).0, put(Tex { kind: 3, layers: 2, ..flat(123, 16, 4, 4) }, &|_| 0.0), put(Tex { kind: 7, size: [4, 4, 2], ..flat(125, 16, 4, 4) }, &|i| i as f32), put(flat(252, 4, 4, 4), &|i| i as f32 / 16.0), put(Tex { kind: 5, ..flat(125, 16, 4, 4) }, &|i| (i / 64) as f32)];
        // The same texture through a view of its second slice, and a sampler of the program's.
        let view = m.state(8, &[kinds[2], 123 | 3 << 16, 0, 0, 1, 0, 0, 0, 2, 0]);
        let sampler = m.state(3, &[1 << 31 | 2 << 8 | 2 << 12, 0, 0, 1000f32.to_bits(), 0, 0]);
        let p = m.pipeline(0xb, &[Is(0, m.shader(shader!("textures")))]);
        l.run(1, &[], &[Pass::new(1).add(0xd0, &[p]).add(0xcb, &[0, 1, out, 0, 0]).add(0xce, &[0, 6, kinds[0], kinds[1], view, kinds[3], kinds[4], kinds[5]]).add(0xcc, &[0, 1, sampler]).add(0xc8, &[4, 0, 1, 0, 1, 0, 4, 0, 1, 0, 1, 0])]);
        let g = l.mac.getf(at, 16 * 48);
        for i in 0..16 {
            let (o, first) = (&g[i * 48..], (i * 4) as f32);
            assert_eq!((o[0], o[8], o[9], o[20], o[24]), (first, first, first + 1.0, 64.0 + first, 64.0 + first), "{i}");
            assert_eq!((o[33], o[36], &o[40..48]), (i as f32 / 16.0, [1.0, 2.0, 5.0, 0.0, 3.0, 4.0][i % 6], &[4.0, 2.0, 1.0, 2.0, 2.0, 4.0, 0.0, 0.0][..]), "{i}");
        }
        let (written, wt) = (kinds[1], l.mac.object(1, kinds[1]).unwrap());
        l.show(written);
        let wt = words(&wt.about).nth(2).unwrap() as usize * PAGE;
        assert_eq!(l.mac.getf(wt + 5 * 16, 4), [0.375, 0.375, 0.25, 1.0]);
        // Empty slots read as zeros, a texture lies in a buffer, and the kernel's second buffer may only be read.
        let m = &l.mac;
        let ((lines, lt), number) = (m.floats(&(0..256).map(|n| n as f32).collect::<Vec<_>>()), m.last.get());
        let texels = m.add(8, &[&[9, 0x40, 0, number, 256, 0, 256, 0][..], &Tex { kind: 9, ..flat(125, 16, 16, 1) }.record()].concat());
        let both = m.add(8, &[&[9, 0x40, 0, lines, 512, 0, 256, 0][..], &flat(125, 16, 4, 1).record()].concat());
        let p = m.pipeline(0xb, &[Is(0, m.shader(shader!("more_textures")))]);
        let _ = texels;
        l.run(1, &[], &[Pass::new(1).add(0xd0, &[p]).add(0xcb, &[0, 1, out, 0, 0]).add(0xce, &[1, 1, both]).add(0xce, &[10, 1, texels]).add(0xc8, &[1, 0, 1, 0, 1, 0, 4, 0, 1, 0, 1, 0])]);
        let g = l.mac.getf(at, 80);
        assert_eq!((g[16], g[20], g[36], l.mac.getf(lt + 512, 1)[0], l.mac.getf(lt + 768, 1)[0]), (128.0, 129.0, 0.0, 129.0, 192.0));
        assert_eq!((g[13 * 4], g[14 * 4 - 1]), (64.0, 67.0));
        let m = &l.mac;
        let p = m.pipeline(0xb, &[Is(0, m.shader(shader!("work")))]);
        let (fixed, ft) = m.floats(&[1.0; 64]);
        m.fixed.borrow_mut().push(ft);
        l.run(1, &[], &[Pass::new(1).add(0xd0, &[p]).add(0xcb, &[0, 1, fixed, 0, 0]).add(0xc8, &[1, 0, 1, 0, 1, 0, 4, 0, 1, 0, 1, 0])]);
        assert_eq!(l.mac.getf(ft, 64), [1.0; 64]);   // the kernel wrote into its own copy
        assert_eq!(l.r.about_pipeline(&l.mac, 1, p)[2], 0);
        l.fine();
    });
}

/// A video's brightness and colours are two planes of one picture.
#[test]
fn draws_into_planes() {
    each(|l| {
        let m = &l.mac;
        let at = m.room(4096);
        m.put(at, &[7; 4096]);
        let picture = m.add_to(0, 4, &[PAGE as u32, 0, (at / PAGE) as u32, 0x34323066, 2, 0, 8, 8, 0x100_0040, 1024, 4, 4, 0x200_0080]);
        let part = |plane: u32, t: Tex| m.add(5, &[&[picture, 0, 0xc, 0x30, 0][..], &t.record(), &[plane]].concat());
        let (bright, colours) = (part(0, flat(10, 1, 8, 8)), part(1, flat(30, 2, 4, 4)));
        let fill = |t, c: [f64; 4]| Pass::draw(&[(0, t, 0, 2, 1, c)], None, 0);
        l.run(1, &[], &[fill(bright, [1.0, 0.0, 0.0, 1.0]), fill(colours, [0.2, 0.4, 0.0, 1.0])]);
        l.r.show(&l.mac, 0, &[picture]); l.wait();
        assert_eq!((l.mac.get(at, 9), l.mac.get(at + 7 * 64, 8)), (vec![255, 255, 255, 255, 255, 255, 255, 255, 7], vec![255; 8]));
        assert_eq!((l.mac.get(at + 1024, 9), l.mac.get(at + 1024 + 3 * 128, 2)), (vec![51, 102, 51, 102, 51, 102, 51, 102, 7], vec![51, 102]));
        l.fine();
    });
}

/// While someone types, the GPU doesn't fall asleep between the letters. Intel's needs 0.4 s to wake up.
#[test]
fn stays_awake() {
    each(|l| {
        let t = l.mac.texture(flat(80, 4, 64, 64)).0;
        let mut times: Vec<_> = (0..5).map(|_| {
            for _ in 0..4 { std::thread::sleep(std::time::Duration::from_millis(100)); l.r.stay_awake(&l.mac); }
            let start = std::time::Instant::now();
            l.run(1, &[], &[Pass::draw(&[(0, t, 0, 2, 1, [1.0; 4])], None, 0)]);
            start.elapsed().as_millis()
        }).collect();
        times.sort();
        assert!(times[2] < 200, "{times:?}");
        l.fine();
    });
}

/// macOS maps a new shader's memory a moment after its pipeline is in the list, and the engine can look in between.
#[test]
fn waits_for_a_pipelines_shader() {
    each(|l| {
        let (out, at) = l.mac.buffer(&[0; 65536]);
        let p = l.mac.pipeline(0xb, &[Is(0, l.mac.last.get() + 2)]);
        l.r.look_ahead(&l.mac, 1);
        l.mac.shader(shader!("positions"));
        l.run(1, &[], &[Pass::new(1).add(0xd0, &[p]).add(0xcb, &[0, 1, out, 0, 0]).add(0xca, &[13, 0, 7, 0, 3, 0, 4, 0, 4, 0, 2, 0])]);
        assert_eq!(l.mac.get32(at + 16, 1)[0] & 0xff, 1);
        l.fine();
    });
}

/// CoreImage keeps pictures with some room and uses a corner of them, each time of another size.
#[test]
fn uses_a_corner_of_a_picture() {
    each(|l| {
        let m = &l.mac;
        let at = m.room(16 * 64);
        let picture = m.add_to(0, 4, &[PAGE as u32, 0, (at / PAGE) as u32, 0x42475241, 1, 0, 16, 16, 64]);
        let part = |w: u32, h: u32| m.add(5, &[&[picture, 0, 0xc, 0x38, 0][..], &Tex { ..flat(80, 4, w, h) }.record()].concat());
        let (whole, corner) = (part(16, 16), part(8, 4));
        let (to, tt) = m.buffer(&[0; 4096]);
        let fill = |t, c: [f64; 4]| Pass::draw(&[(0, t, 0, 2, 1, c)], None, 0);
        let copy = |t, w, h| { let mut c = vec![t, to, 0, 0, 0, 0, 0, 0, w, 0, h, 0, 1, 0]; c.extend([0, 0, 64, 0, 0, 0, 0, 0]); Pass::new(2).add(0x12e, &c) };
        l.run(1, &[], &[fill(whole, [1.0, 0.0, 0.0, 1.0]), fill(corner, [0.0, 0.0, 1.0, 1.0]), copy(whole, 16, 16)]);
        let (red, blue) = ([0, 0, 255, 255], [255, 0, 0, 255]);
        for (x, y, wanted) in [(0, 0, blue), (7, 3, blue), (8, 3, red), (7, 4, red), (15, 15, red)] { assert_eq!(l.mac.get(tt + y * 64 + x * 4, 4), wanted, "{x} {y}"); }
        l.run(1, &[], &[fill(whole, [1.0, 0.0, 0.0, 1.0]), copy(corner, 8, 4)]);
        assert_eq!(l.mac.get(tt, 4), red);
        l.run(1, &[], &[fill(corner, [0.0, 0.0, 1.0, 1.0])]);
        l.r.show(&l.mac, 0, &[picture]); l.wait();
        assert_eq!((l.mac.get(at, 4), l.mac.get(at + 32, 4)), (blue.to_vec(), red.to_vec()));
        // Four pixels as one texel.
        let four = l.mac.add(5, &[&[picture, 0, 0xc, 0x38, 0][..], &flat(123, 16, 4, 16).record()].concat());
        l.run(1, &[], &[fill(four, [257.0, 2.0, 3.0, 4.0]), copy(whole, 16, 16)]);
        assert_eq!(l.mac.get(tt + 15 * 64, 16), [1, 1, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
        l.fine();
    });
}

/// A picture that programs share is one: what one draws, the other sees. It goes to the Mac when it asks, and memory that goes away and comes back keeps the content.
#[test]
fn shares_pictures() {
    each(|l| {
        let m = &l.mac;
        let at = m.room(16 * 64);
        let picture = m.add_to(0, 4, &[PAGE as u32, 0, (at / PAGE) as u32, 0x42475241, 1, 0, 15, 16, 64]);
        let t = [&[picture, 0, 0xc, 0x38, 0][..], &Tex { ..flat(80, 4, 15, 16) }.record()].concat();
        let (one, two) = (m.add_to(1, 5, &t), m.add_to(2, 5, &t));
        let (to, tt) = m.buffer(&[0; 4096]);
        let about = m.object(1, to).unwrap();
        m.objects.borrow_mut().insert((2, to), about);
        l.run(1, &[], &[Pass::draw(&[(0, one, 0, 2, 1, [1.0, 0.2, 0.0, 1.0])], None, 0)]);
        assert_eq!(l.mac.get(at, 4), [0; 4]);
        let mut w = vec![two, to, 0, 0, 0, 0, 0, 0, 15, 0, 16, 0, 1, 0]; w.extend([0, 0, 64, 0, 0, 0, 0, 0]);
        let copy = Pass::new(2).add(0x12e, &w);
        l.run(2, &[two], &[copy.clone()]);
        assert_eq!(l.mac.get(tt + 64, 4), [0, 51, 255, 255]);
        l.r.show(&l.mac, 0, &[picture]); l.wait();
        assert_eq!((l.mac.get(at + 64, 4), l.mac.get(at + 60, 4)), (vec![0, 51, 255, 255], vec![0; 4]));
        // The same picture for the screen, whose lines have no room after them.
        let frame = l.mac.room(4096);
        assert!(l.r.screen(&l.mac, picture, l.mac.window(0, frame as u64, 4096).unwrap()).is_some()); l.wait();
        assert_eq!((l.mac.get(frame, 4), l.mac.get(frame + 16 * 15 * 4 - 4, 4), l.mac.get(frame + 16 * 15 * 4, 4)), (vec![0, 51, 255, 255], vec![0, 51, 255, 255], vec![0; 4]));
        l.r.unmapped(0, at as u64, 4096);
        l.mac.put(at, &[9; 1024]);
        l.r.changed(0, picture);
        l.run(2, &[], &[copy]);
        assert_eq!(l.mac.get(tt + 64, 4), [9; 4]);
        l.r.forget(0, picture);
        // A program asks for its own texture with a mark in the work.
        let (own, ot) = l.mac.texture(flat(70, 4, 8, 8));
        l.run(1, &[], &[Pass::draw(&[(0, own, 0, 2, 1, [0.2, 0.0, 1.0, 1.0])], None, 0)]);
        assert_eq!(l.mac.get(ot, 4), [0; 4]);
        l.r.work(&l.mac, &Work { task: 1, uses: vec![Use { object: own, changed: false, written: false, wanted: true }], pieces: vec![] }); l.wait();
        assert_eq!(l.mac.get(ot, 4), [51, 0, 255, 255]);
        l.fine();
    });
}

/// Mapping thousands of pages one by one took up to 37 s when Windows had little memory left, and macOS's whole screen stood still. So pictures in many parts are copied, and only their own bytes go back.
#[test]
fn copies_scattered_pictures() {
    // A small and a large one.
    for (w, h, line) in [(15, 16, 64), (700, 700, 2816)] { each(|l| {
        let m = &l.mac;
        let len = (h as usize * line).next_multiple_of(PAGE);
        let at = m.room(len);
        let picture = m.add_to(0, 4, &[len as u32, 0, (at / PAGE) as u32, 0x42475241, 1, 0, w, h, line as u32]);
        let part = |w: u32, h: u32| m.add(5, &[&[picture, 0, 0xc, 0x38, 0][..], &Tex { ..flat(80, 4, w, h) }.record()].concat());
        let (whole, corner) = (part(w, h), part(8, 4));
        let (to, tt) = m.buffer(&[0; 4096]);
        let wide = w as usize;
        let beside = at + wide * 4;
        m.put(beside + line, &[9; 4]);
        l.mac.windows.borrow_mut().clear();
        l.run(1, &[], &[Pass::draw(&[(0, whole, 0, 2, 1, [1.0, 0.0, 0.0, 1.0])], None, 0)]);
        l.r.show(&l.mac, 0, &[picture]);
        // The next work sees it before it is in the Mac's memory, and what the Mac writes beside it stays.
        let mut c = vec![corner, to, 0, 0, 0, 0, 0, 0, 8, 0, 4, 0, 1, 0]; c.extend([0, 0, 64, 0, 0, 0, 0, 0]);
        let w = l.order(1, &[], &[Pass::new(2).add(0x12e, &c)]);
        l.r.work(&l.mac, &Work::read(&w).unwrap());
        l.mac.put(beside, &[7; 4]);
        l.wait();
        let red = [0, 0, 255, 255];
        assert_eq!((l.mac.get(tt, 4), l.mac.get(beside + line - 4, 4), l.mac.get(beside, 4), l.mac.get(beside + line, 4)), (red.to_vec(), red.to_vec(), vec![7; 4], vec![9; 4]));
        for y in 0..h as usize { assert_eq!(l.mac.get(at + y * line, wide * 4), red.repeat(wide), "line {y}"); }
        if l.mac.scattered { assert!(!l.mac.windows.borrow().contains(&at), "the picture was mapped"); }
        l.fine();
    }); }
}

/// macOS or a program in it can send anything. Each word of real orders is replaced by numbers that hurt.
#[test]
fn survives_nonsense() {
    each(|l| {
        let m = &l.mac;
        let (white, (t, _), (b, bt)) = (m.texture(flat(70, 4, 4, 4)).0, m.texture(flat(70, 4, 40, 40)), m.buffer(&bytes(&[1; 2048])));
        let p = square(m, vec![List(8, vec![vec![Is(1, 70)]])]);
        let k = m.pipeline(0xb, &[Is(0, m.shader(shader!("positions")))]);
        let s = m.state(3, &[1 << 31, 0, 0, 0, 0, 0]);
        let draw = Pass::draw(&[(0, t, 0, 2, 1, [1.0; 4])], None, b).add(0x74, &[p]).add(0x72, &[0, 1, white]).add(0x70, &[0, 1, s]).add(0x84, &[0, 0, 1, 0]).add(0x75, &[1, 0, 1, 0, 9, 0, 9, 0]).add(0x05, &[4 << 16, 1 | 5050 << 16, 4]).add(0x07, &[4, b, 4]).add(0x0b, &[4, b, 4 << 16, 1, 5050]).add(0x10, &[0, 0, b, 4]);
        let mut to = vec![b, t, 0, 0, 160, 0, 0, 0, 8, 0, 8, 0, 1, 0]; to.extend([0; 8]);
        let mut over = vec![white, t, 0, 0, 0, 0, 0, 0, 2, 0, 2, 0, 1, 0]; over.extend([1, 0, 1, 0, 0, 0, 0, 0]);
        let copy = Pass::new(2).add(0x12c, &to).add(0x12f, &over).add(0x12d, &[b, b, 0, 0, 4096, 0, 100, 0]).add(0x132, &[b, 5, 0, 9, 0, 1]).add(0x133, &[t]).add(0x13e, &[t, t, 0, 0, 0]);
        let work = Pass::new(1).add(0xd0, &[k]).add(0xca, &[5, 0, 1, 0, 1, 0, 4, 0, 1, 0, 1, 0]);
        // This kernel writes for each thread, and nothing checks where: a shader that writes past its buffer can end the GPU's driver, see the next test.
        let work = Pass([&work.0[..5], &[0xcb, 28, 0, 1, m.private(8 << 20), 0, 0], &work.0[5..]].concat());
        let mark = l.mac.next.get();
        let (mut x, mut tried) = (0x2545_f491u32, 0);
        for pass in [&draw, &copy, &work] {
            l.run(1, &[], std::slice::from_ref(pass));
            for at in 0..pass.0.len() { for bad in [0, 1, 0xffff, 0x10000, 0x7fff_ffff, u32::MAX, b, t, p, k] {
                // Sending the GPU to work for minutes isn't nonsense but slow; its driver ends that, which is the next test.
                if pass.0[1] == 1 && (5..12).contains(&at) { continue; }
                if (pass.0[1] == 1 && at > 13 || pass.0[1] == 0 && at > 190) && bad > 0xffff { continue; }
                l.mac.put(bt, &bytes(&[1; 2048]));
                let mut w = pass.clone(); w.0[at] = bad;
                l.mac.next.set(mark);
                l.run(1, &[], &[w]);
                tried += 1;
            } }
            // The same with objects: a description that changes while it is used.
            for n in [t, b, p, k, s, white] {
                let good = l.mac.object(1, n).unwrap();
                for _ in 0..60 {
                    x ^= x << 13; x ^= x >> 17; x ^= x << 5;
                    let mut o = good.clone(); let at = x as usize % o.about.len(); o.about[at] = (x >> 16) as u8;
                    l.mac.objects.borrow_mut().insert((1, n), o);
                    l.mac.put(bt, &bytes(&[1; 2048]));
                    l.mac.next.set(mark);
                    l.run(1, &[n], std::slice::from_ref(pass));
                    tried += 1;
                }
                l.mac.objects.borrow_mut().insert((1, n), good);
            }
            quiet();
        }
        assert!(!l.r.vulkan.lost.load(Relaxed), "the GPU was lost");
        println!("    {tried} wrong orders, {} different lines", l.log.lock().unwrap().len());
    });
}

/// The GPU's driver can go away. The next work runs on a new device, with what is in the Mac's memory.
#[test]
fn comes_back_after_the_gpu_was_lost() {
    each(|l| {
        let (t, at) = l.mac.texture(flat(70, 4, 8, 8));
        let pass = [Pass::draw(&[(0, t, 0, 2, 1, [1.0; 4])], None, 0)];
        l.run(1, &[], &pass);
        l.r.vulkan.lost.store(true, Relaxed);
        l.wait();   // doesn't hang
        l.run(1, &[], &pass);
        l.show(t);
        assert_eq!(l.mac.get(at, 4), [255; 4]);
        assert_eq!(l.log.lock().unwrap().len(), 2, "{:?}", l.log.lock().unwrap());
    });
}
