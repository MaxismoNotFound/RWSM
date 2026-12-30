//! Passes that draw and passes that compute.
use crate::copy::three;
use crate::formats::Class;
use crate::pipeline::{fill, Fill, Module, Sampling, Target};
use crate::render::{Go, Kept, Seen, QUERIES};
use crate::state::long;
use crate::vulkan::{Look, GENERAL};
use crate::work::Pass;
use crate::{fail, Binding, Dim, Numbers, Result, TABLE};
use ash::vk;
use std::collections::HashMap;

/// The buffers, samplers and textures of a stage, by slot: objects, for a buffer its offset too, for a sampler its own levels if it has some.
#[derive(Clone, Default)]
struct Slots { buffers: [(u32, u64); 31], samplers: [(u32, Option<(f32, f32)>); 16], textures: HashMap<u32, u32> }

impl Slots {
    fn buffers(&mut self, c: &[u32]) -> Result<()> {
        for n in 0..c[1] as usize { let (Some(s), Some(&[object, low, high])) = (self.buffers.get_mut(c[0] as usize + n), c.get(2 + n * 3..5 + n * 3)) else { fail!("slots {} and {} more", c[0], c[1]) }; *s = (object, long(low, high)); }
        Ok(())
    }
    fn offset(&mut self, c: &[u32]) -> Result<()> { let Some(s) = self.buffers.get_mut(c[0] as usize) else { fail!("slot {}", c[0]) }; s.1 = long(c[1], c[2]); Ok(()) }
    fn samplers(&mut self, c: &[u32], levels: bool) -> Result<()> {
        let each = if levels { 3 } else { 1 };
        for n in 0..c[1] as usize { let (Some(s), Some(w)) = (self.samplers.get_mut(c[0] as usize + n), c.get(2 + n * each..2 + n * each + each)) else { fail!("slots {} and {} more", c[0], c[1]) }; *s = (w[0], levels.then(|| (f32::from_bits(w[1]), f32::from_bits(w[2])))); }
        Ok(())
    }
    fn textures(&mut self, c: &[u32]) -> Result<()> {
        for n in 0..c[1] { let (true, Some(&t)) = (c[0] < 128 && c[0] + n < 128, c.get(2 + n as usize)) else { fail!("slots {} and {} more", c[0], c[1]) }; self.textures.insert(c[0] + n, t); }
        Ok(())
    }
}

/// What a pass draws into, ready for Vulkan.
struct Goal { view: vk::ImageView, into: Option<vk::ImageView>, seen: Seen, resolved: Option<Seen>, clear: Option<vk::ClearValue>, class: Class }
#[derive(Default)]
struct Goals { colors: Vec<Option<Goal>>, depth: Option<Goal>, stencil: Option<Goal>, size: [u32; 2], layers: u32, target: Target }

/// A pass that was started: its settings so far, with the Mac's numbers. It can go on in the next piece.
pub struct Open {
    pub pass: Pass, start: Vec<u32>, slots: [Slots; 2], goals: Option<Goals>, /// Its targets are cleared.
    begun: bool, pipeline: u32, depth: u32, blend: [f32; 4], cull: u32, clip: u32, front: u32, fill: u32, bias: [f32; 3], stencil: [u32; 2], scissors: Vec<[u64; 4]>, viewports: Vec<[f64; 6]>, visible: (u64, u64), line: f32, /// Store actions that were told later.
    stores: HashMap<u32, u32>, room: Vec<(u32, u32)>, /// Must be given to Vulkan again: what the shaders use, the other settings.
    bind: bool, state: bool,
}

/// A draw with the Mac's numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Draw {
    Plain { kind: u32, start: u64, count: u64, times: u64, first: u64 },
    Indexed { kind: u32, wide: bool, buffer: u32, offset: u64, count: u64, times: u64, base: i64, first: u64 },
    Told { kind: u32, buffer: u32, offset: u64 },
    IndexedTold { kind: u32, wide: bool, index: u32, index_offset: u64, buffer: u32, offset: u64 },
}

impl Draw {
    fn read(what: u32, c: &[u32]) -> Option<Draw> {
        let (two, low, high) = (|n: usize| long(c[n], c[n + 1]), |n: usize| c[n] & 0xffff, |n: usize| c[n] >> 16);
        let plain = |kind, start, count, times, first| Draw::Plain { kind, start, count, times, first };
        let indexed = |offset, count, times, base, first| Draw::Indexed { kind: low(0), wide: high(0) != 0, buffer: c[1], offset, count, times, base, first };
        Some(match what {
            0x00 => plain(c[0], two(1), two(3), 1, 0),
            0x01 => plain(c[0], low(1) as u64, high(1) as u64, 1, 0),
            0x02 => plain(c[6], two(0), two(2), two(4), 0),
            0x03 => plain(high(1), low(0) as u64, high(0) as u64, low(1) as u64, 0),
            0x04 => plain(c[8], two(0), two(2), two(4), two(6)),
            0x05 => plain(low(2), low(0) as u64, high(0) as u64, low(1) as u64, high(1) as u64),
            0x06 => indexed(two(4), two(2), 1, 0, 0),
            0x07 => indexed(high(2) as u64, low(2) as u64, 1, 0, 0),
            0x08 => indexed(two(4), two(2), two(6), 0, 0),
            // The last number has 16 bits: what macOS leaves above it isn't 0.
            0x09 => indexed(high(2) as u64, low(2) as u64, low(3) as u64, 0, 0),
            0x0a => indexed(two(2), two(4), two(6), two(8) as i64, two(10)),
            0x0b => indexed(low(2) as u64, high(2) as u64, low(3) as u64, (high(3) as i16) as i64, c[4] as u64),
            0x10 => Draw::Told { kind: c[3], buffer: c[2], offset: two(0) },
            0x11 => Draw::IndexedTold { kind: low(0), wide: high(0) != 0, index: c[1], index_offset: two(3), buffer: c[2], offset: two(5) },
            _ => return None,
        })
    }
    fn kind(&self) -> u32 { match *self { Draw::Plain { kind, .. } | Draw::Indexed { kind, .. } | Draw::Told { kind, .. } | Draw::IndexedTold { kind, .. } => kind } }
}
fn small<T: TryInto<u32>>(n: T) -> Result<u32> { n.try_into().map_err(|_| "a number of more than 32 bits".into()) }

/// How `threads` are divided into groups along one side: threads in each group, how many, the first group. Metal lets the last group be smaller, and Vulkan can't do more than `most` at once.
fn parts(threads: u64, group: u32, most: u32) -> Vec<(u32, u32, u32)> {
    let (whole, rest) = (threads / group as u64, (threads % group as u64) as u32);
    let mut all: Vec<_> = (0..whole).step_by(most.max(1) as usize).map(|first| (group, (whole - first).min(most as u64) as u32, first as u32)).collect();
    if rest > 0 { all.push((rest, 1, whole as u32)); }
    all
}

impl Open {
    pub fn new(pass: Pass) -> Open { Open { pass, start: vec![], slots: Default::default(), goals: None, begun: false, pipeline: 0, depth: 0, blend: [0.0; 4], cull: 0, clip: 0, front: 0, fill: 0, bias: [0.0; 3], stencil: [0; 2], scissors: vec![], viewports: vec![], visible: (0, 0), line: 1.0, stores: HashMap::new(), room: vec![], bind: true, state: true } }
    /// Another list of commands: Vulkan has to be told everything again.
    pub fn again(&mut self) { (self.goals, self.bind, self.state) = (None, true, true); }
}

impl Go<'_> {
    pub fn render(&mut self, o: &mut Open, what: u32, c: &[u32]) -> Result<()> {
        let float = |n: usize| f32::from_bits(c[n]);
        let floats = |at: usize| std::array::from_fn(|n| f64::from_bits(long(c[at + n * 2], c[at + 1 + n * 2])));
        let longs = |at: usize| std::array::from_fn(|n| long(c[at + n * 2], c[at + 1 + n * 2]));
        if let Some(d) = Draw::read(what, c) { return self.draw(o, d); }
        match what {
            0x1a => { self.outside(); (o.start, o.goals, o.begun) = (c.to_vec(), None, false); }
            0x0c..=0x13 => fail!("curved surfaces"),
            // What comes next can read what was drawn before.
            0x16 | 0x17 | 0x85 => self.outside(),
            0x18 | 0x19 | 0x87 | 0x89 => {}
            0x6e => { o.slots[1].buffers(c)?; o.bind = true; }
            0x7d => { o.slots[0].buffers(c)?; o.bind = true; }
            0x6f => { o.slots[1].offset(c)?; o.bind = true; }
            0x7e => { o.slots[0].offset(c)?; o.bind = true; }
            0x70 | 0x71 => { o.slots[1].samplers(c, what == 0x71)?; o.bind = true; }
            0x7f | 0x80 => { o.slots[0].samplers(c, what == 0x80)?; o.bind = true; }
            0x72 => { o.slots[1].textures(c)?; o.bind = true; }
            0x81 => { o.slots[0].textures(c)?; o.bind = true; }
            0x74 => (o.pipeline, o.bind) = (c[0], true),
            0x66 => { o.stores.insert(c[1], c[0]); }
            0x69 | 0x78 => { o.stores.insert(what, c[0]); }
            0x84 => { if let (Some((n, at)), true) = (self.query, self.drawing) { unsafe { self.v.dev.cmd_end_query(self.f.cmd, self.f.queries, n); } self.asked.push((n, at)); self.query = None; } o.visible = (long(c[0], c[1]), long(c[2], c[3])); }
            _ => {
                o.state = true;
                match what {
                    0x65 => o.blend = [0, 1, 2, 3].map(float),
                    0x68 => o.depth = c[0],
                    0x6b => o.cull = c[0],
                    0x6c => o.bias = [0, 1, 2].map(float),
                    0x6d => (o.clip, o.bind) = (c[0], true),
                    0x73 => o.front = c[0],
                    0x7c => (o.fill, o.bind) = (c[0], true),
                    0x75 => o.scissors = vec![longs(0)],
                    0x82 => o.viewports = vec![floats(0)],
                    0x76 | 0x83 => {
                        let (n, each) = (long(c[0], *c.get(1).unwrap_or(&0)), if what == 0x76 { 8 } else { 12 });
                        if n == 0 || n > 16 || c.len() < 2 + n as usize * each { fail!("{n} at once") }
                        let at = |i: usize| 2 + i * each;
                        if what == 0x76 { o.scissors = (0..n as usize).map(|i| longs(at(i))).collect(); } else { o.viewports = (0..n as usize).map(|i| floats(at(i))).collect(); }
                    }
                    0x77 => o.stencil = [c[0], c[1]],
                    0x88 => o.line = float(0),
                    _ => fail!("not for drawing"),
                }
            }
        }
        Ok(())
    }

    /// A target: texture, texture to resolve into, places, what to do at the start and the end, colour.
    fn goal(&mut self, w: &[u32], store: Option<u32>, colour: bool, layers: u32) -> Result<Option<Goal>> {
        let (low, high) = (|n: usize| w[n] & 0xffff, |n: usize| w[n] >> 16);
        if w[0] == 0 { return Ok(None); }
        let look = |g: &mut Self, texture: u32, level: u32, slice: u32, plane: u32| {
            let s = g.texture(texture)?;
            let i = &s.pic.image;
            let first = if i.about.kind == 7 { plane } else { slice };
            let slices = if i.about.kind == 7 { i.size(s.levels.0 + level)[2] } else { s.slices.1 };
            if level >= s.levels.1 || first.checked_add(layers).is_none_or(|end| end > slices) { fail!("level {level} and slice {first} of a target that has {} and {slices}", s.levels.1) }
            let deep = i.format.class == Class::Depth;
            if deep == colour { fail!("a target of format {:?}", i.format.vk) }
            let (aspect, usage) = if deep { (i.format.aspect(), vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT) } else { (vk::ImageAspectFlags::COLOR, vk::ImageUsageFlags::COLOR_ATTACHMENT) };
            let view = i.look(Look { kind: vk::ImageViewType::TYPE_2D_ARRAY, format: if deep { i.about.format } else { s.format }, aspect, levels: (s.levels.0 + level, 1), slices: (if i.about.kind == 7 { first } else { s.slices.0 + first }, layers), usage })?;
            g.writes(&s);
            Ok((view, s))
        };
        let (view, seen) = look(self, w[0], low(2), high(2), low(3))?;
        let store = store.filter(|_| high(5) == 4).unwrap_or(high(5));
        let (into, resolved) = if w[1] != 0 && matches!(store, 2 | 3) { let (v, s) = look(self, w[1], high(3), low(4), high(4))?; (Some(v), Some(s)) } else { (None, None) };
        let class = self.v.format(seen.format)?.0.class;
        let number = |n: usize| f64::from_bits(long(w[7 + n * 2], w[8 + n * 2]));
        let clear = (low(5) == 2).then(|| if !colour { vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: if w.len() > 8 { number(0) as f32 } else { 0.0 }.clamp(0.0, 1.0), stencil: w[7] } } }
            else { let n = [0, 1, 2, 3].map(number); vk::ClearValue { color: match class { Class::Int => vk::ClearColorValue { int32: n.map(|x| x as i32) }, Class::Uint => vk::ClearColorValue { uint32: n.map(|x| x as u32) }, _ => vk::ClearColorValue { float32: n.map(|x| x as f32) } } } });
        Ok(Some(Goal { view, into, seen, resolved, clear, class }))
    }

    /// The targets of the pass, looked up once for each list of commands.
    fn goals(&mut self, o: &mut Open) -> Result<()> {
        if o.goals.is_some() { return Ok(()); }
        let w = std::mem::take(&mut o.start);
        let found = self.find_goals(&w, &o.stores);
        o.start = w;
        o.goals = Some(found?);
        Ok(())
    }
    fn find_goals(&mut self, w: &[u32], stores: &HashMap<u32, u32>) -> Result<Goals> {
        if w.is_empty() { fail!("no start of the pass") }
        let layers = w[140].clamp(1, self.v.limits.max_framebuffer_layers);
        let mut g = Goals { layers, ..Default::default() };
        for n in 0..8 { g.colors.push(self.goal(&w[19 + n * 15..34 + n * 15], stores.get(&(n as u32)).copied(), true, layers)?); }
        g.depth = self.goal(&w[..10], stores.get(&0x69).copied(), false, layers)?;
        g.stencil = self.goal(&w[10..18], stores.get(&0x78).copied(), false, layers)?;
        if let (Some(d), Some(s)) = (&g.depth, &g.stencil) { if d.view != s.view { fail!("depth and stencil in two textures") } }
        while g.colors.last().is_some_and(|c| c.is_none()) { g.colors.pop(); }
        let all: Vec<&Goal> = g.colors.iter().flatten().chain(&g.depth).chain(&g.stencil).collect();
        // The smallest target decides, and the pass can be told to be smaller still.
        let level = |t: u32, at: usize| if t == 0 { 0 } else { w[at] & 0xffff };
        let mut size = [w[142], w[144]].map(|s| if s == 0 { u32::MAX } else { s });
        let places = (0..g.colors.len()).map(|n| (g.colors[n].as_ref(), level(w[19 + n * 15], 21 + n * 15))).chain([(g.depth.as_ref(), level(w[0], 2)), (g.stencil.as_ref(), level(w[10], 12))]);
        for (goal, level) in places { if let Some(a) = goal { let s = a.seen.pic.image.size(a.seen.levels.0 + level); size = [size[0].min(s[0]), size[1].min(s[1])]; } }
        let samples: Vec<u32> = all.iter().map(|a| a.seen.pic.image.about.samples).collect();
        if samples.iter().any(|&s| s != samples[0]) { fail!("targets with different samples") }
        g.target = Target { samples: samples.first().copied().unwrap_or(1) as u8, ..Default::default() };
        for (n, c) in g.colors.iter().enumerate() { g.target.colors[n] = c.as_ref().map_or(0, |c| c.seen.format); }
        if let Some(d) = &g.depth { g.target.depth = d.seen.pic.image.about.format; }
        if let Some(s) = &g.stencil { g.target.stencil = s.seen.pic.image.about.format; }
        if size.iter().any(|&s| s == u32::MAX || s > 16384) { fail!("no targets") }
        g.size = size;
        Ok(g)
    }

    /// Starts or goes on with drawing. `last`: only to resolve several samples into one.
    fn begin(&mut self, o: &mut Open, last: bool) -> Result<()> {
        if self.drawing { return Ok(()); }
        self.goals(o)?;
        self.settle();
        let g = o.goals.as_ref().unwrap();
        let with = |a: &Option<Goal>| {
            let Some(a) = a else { return vk::RenderingAttachmentInfo::default() };
            let mut i = vk::RenderingAttachmentInfo::default().image_view(a.view).image_layout(GENERAL).load_op(vk::AttachmentLoadOp::LOAD).store_op(vk::AttachmentStoreOp::STORE);
            if let (Some(c), false) = (a.clear, o.begun) { i = i.load_op(vk::AttachmentLoadOp::CLEAR).clear_value(c); }
            // shortcut: depth takes the first sample, whatever filter the Mac asked for.
            if let (Some(to), true) = (a.into, last) { i = i.resolve_image_view(to).resolve_image_layout(GENERAL).resolve_mode(if a.class == Class::Float { vk::ResolveModeFlags::AVERAGE } else { vk::ResolveModeFlags::SAMPLE_ZERO }); }
            i
        };
        let colors: Vec<_> = g.colors.iter().map(with).collect();
        let (depth, stencil) = (with(&g.depth), with(&g.stencil));
        let mut info = vk::RenderingInfo::default().render_area(vk::Rect2D { offset: Default::default(), extent: vk::Extent2D { width: g.size[0], height: g.size[1] } }).layer_count(g.layers).color_attachments(&colors);
        if g.depth.is_some() { info = info.depth_attachment(&depth); }
        if g.stencil.is_some() { info = info.stencil_attachment(&stencil); }
        unsafe { self.v.dev.cmd_begin_rendering(self.f.cmd, &info); }
        (self.drawing, o.begun) = (true, true);
        Ok(())
    }

    /// The end of a pass. Clearing happens even if nothing was drawn.
    pub fn finish(&mut self, o: &mut Open) -> Result<()> {
        if o.start.is_empty() { return Ok(()); }
        // The store actions can have come since.
        if !o.stores.is_empty() { self.outside(); o.goals = None; }
        self.goals(o)?;
        let g = o.goals.as_ref().unwrap();
        let all = || g.colors.iter().flatten().chain(&g.depth).chain(&g.stencil);
        let (clears, resolves) = (all().any(|a| a.clear.is_some()), all().any(|a| a.into.is_some()));
        for s in all().flat_map(|a| std::iter::once(&a.seen).chain(&a.resolved)).cloned().collect::<Vec<_>>() { self.writes(&s); }
        if clears && !o.begun || resolves { self.outside(); self.begin(o, resolves)?; }
        self.outside();
        Ok(())
    }

    /// Writes how many pixels were visible.
    pub fn answers(&mut self, o: &Open) {
        let asked = std::mem::take(&mut self.asked);
        if asked.is_empty() || o.start.is_empty() { return; }
        let b = match self.buffer(self.task, o.start[139]) { Ok(b) => b, Err(e) => return self.r.say(format!("counting pixels: {e}")) };
        self.settle();
        let mut seen = std::collections::HashSet::new();
        for (n, at) in asked {
            if at % 8 != 0 || !b.holds(at, 8) { self.r.say(format!("counting pixels at {at:#x} of a buffer of {:#x} bytes", b.len)); continue; }
            // shortcut: a count that a barrier cut in two keeps only its last part. Add them up if a program shows wrong occlusion.
            if !seen.insert(at) { self.r.say("counting pixels over a barrier".into()); }
            unsafe { self.v.dev.cmd_copy_query_pool_results(self.f.cmd, self.f.queries, n, 1, b.raw, at, 8, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT); }
        }
    }

    /// A texture the way a shader wants to see it.
    fn view(&mut self, s: &Seen, t: &crate::Texture) -> Result<vk::ImageView> {
        use vk::ImageViewType as V;
        let i = &s.pic.image;
        let class = match s.format { 253 | 261 | 262 => Numbers::Uint, _ => match self.v.format(s.format)?.0.class { Class::Int => Numbers::Int, Class::Uint => Numbers::Uint, _ => Numbers::Float } };
        if (t.dim == Dim::Solid) != (i.about.kind == 7) || (t.dim == Dim::Line) != (i.about.kind < 2) || t.samples != (i.about.samples > 1) || t.numbers != class { fail!("a texture of type {} and format {} for a shader that wants {t:?}", s.kind, s.format) }
        let (kind, count) = match (t.dim, t.layers) { (Dim::Line, false) => (V::TYPE_1D, 1), (Dim::Line, true) => (V::TYPE_1D_ARRAY, s.slices.1), (Dim::Solid, _) => (V::TYPE_3D, 1), (Dim::Cube, false) => (V::CUBE, 6), (Dim::Cube, true) => (V::CUBE_ARRAY, s.slices.1 / 6 * 6), (_, false) => (V::TYPE_2D, 1), (_, true) => (V::TYPE_2D_ARRAY, s.slices.1) };
        if t.dim == Dim::Cube && (s.slices.1 < 6 || i.about.size[0] != i.about.size[1] || i.about.layers % 6 != 0) { fail!("a cube without 6 sides") }
        i.look(Look { kind, format: s.format, aspect: vk::ImageAspectFlags::empty(), levels: (s.levels.0, if t.storage { 1 } else { s.levels.1 }), slices: (s.slices.0, count), usage: if t.storage { vk::ImageUsageFlags::STORAGE } else { vk::ImageUsageFlags::SAMPLED } })
    }

    /// The descriptor set of a shader, and where its table is. `grid`: for compute, see `Binding::Table`.
    fn set(&mut self, m: &Module, slots: &Slots, grid: [[u32; 3]; 5]) -> Result<(vk::DescriptorSet, (vk::Buffer, u64))> {
        let zeros = self.zeros();
        let (mut with, mut table) = (vec![], (vk::Buffer::null(), 0));
        for b in &m.shader.bindings {
            // An empty slot or a wrong object reads as zeros and costs a line in the log, not the draw: often the shader doesn't even use it.
            let found = match *b {
                Binding::Table => {
                    let mut t = [0u8; TABLE as usize];
                    for (n, &(object, offset)) in slots.buffers.iter().enumerate() {
                        let mut at = zeros.address;
                        if object != 0 { match self.buffer(self.task, object) { Ok(b) if b.holds(offset, 0) => at = b.address + offset, Ok(b) => self.r.say(format!("a buffer of {:#x} bytes from {offset:#x} on", b.len)), Err(e) => self.r.say(format!("buffer slot {n}: {e}")) } }
                        t[n * 8..n * 8 + 8].copy_from_slice(&at.to_le_bytes());
                    }
                    if let Some(c) = &m.constants { t[248..256].copy_from_slice(&c.address.to_le_bytes()); }
                    for (n, row) in grid.iter().enumerate() { for (i, x) in row.iter().enumerate() { let at = 256 + n * 16 + i * 4; t[at..at + 4].copy_from_slice(&x.to_le_bytes()); } }
                    table = self.f.put(&t)?;
                    Ok(Fill::Table(table.0, table.1))
                }
                Binding::Texture { slot, texture } => match slots.textures.get(&slot).copied().unwrap_or(0) {
                    0 => Ok(Fill::None),
                    n if texture.dim == Dim::Buffer => match self.kept(self.task, n) { Ok(Kept::Texels(x)) => { self.f.hold(&x); x.keep(&mut self.f); Ok(Fill::Texels(x.raw)) } Ok(_) => Err("something else instead of a texture in a buffer".into()), Err(e) => Err(e) },
                    n => self.texture(n).and_then(|s| { let v = self.view(&s, &texture)?; if texture.storage { self.writes(&s); } Ok(Fill::Image(v)) }),
                },
                Binding::Sampler { slot, compare } => {
                    let (n, levels) = slots.samplers.get(slot as usize).copied().unwrap_or_default();
                    match if n == 0 { Ok(Kept::Nothing) } else { self.kept(self.task, n) } {
                        Ok(Kept::Sampler(s)) => { let (lowest, highest) = levels.unwrap_or((s.lowest, s.highest)); self.sampler(&Sampling::made(s.bits, lowest, highest, compare)).map(Fill::Sampler) }
                        Ok(Kept::Nothing) => self.sampler(&Sampling::made(1 << 31, 0.0, 0.0, compare)).map(Fill::Sampler),
                        Ok(_) => Err("something else instead of a sampler".into()),
                        Err(e) => Err(e),
                    }
                }
                Binding::Fixed { bits, compare } => self.sampler(&Sampling::written(bits, compare)).map(Fill::Sampler),
            };
            with.push(found.unwrap_or_else(|e| { self.r.say(e); Fill::None }));
        }
        let set = self.f.set(m.set)?;
        fill(&self.v, set, m, &with);
        Ok((set, table))
    }

    fn draw(&mut self, o: &mut Open, draw: Draw) -> Result<()> {
        let kind = draw.kind();
        if kind > 4 { fail!("Metal's primitive type {kind}") }
        self.goals(o)?;
        let Kept::Render(p) = self.kept(self.task, o.pipeline)? else { fail!("something else instead of a pipeline") };
        self.f.hold(&p);
        let target = Target { kind: [0, 1, 1, 2, 2][kind as usize], lines: o.fill == 1, clamp: o.clip == 1, ..o.goals.as_ref().unwrap().target };
        let raw = p.on(target)?;
        let parts = p.parts().as_ref().map_err(|e| e.clone())?;
        let (d, cmd) = (self.v.clone(), self.f.cmd);
        let d = &d.dev;
        // Everything that it reads first: bringing something to the GPU ends the drawing for a moment.
        if o.bind {
            let mut sets = vec![self.set(&parts.main, &o.slots[0], Default::default())?.0];
            if let Some(f) = &parts.fragment { sets.push(self.set(f, &o.slots[1], Default::default())?.0); }
            unsafe { d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, parts.layout, 0, &sets, &[]); }
            for &slot in p.buffers.get().into_iter().flatten() {
                let (object, offset) = o.slots[0].buffers[slot as usize];
                let (raw, offset) = match if object == 0 { Err("no buffer for the corners".into()) } else { self.buffer(self.task, object) } { Ok(b) if offset < b.len => (b.raw, offset), Ok(_) => (self.zeros().raw, 0), Err(e) => { self.r.say(e); (self.zeros().raw, 0) } };
                unsafe { d.cmd_bind_vertex_buffers(cmd, slot, &[raw], &[offset]); }
            }
        }
        // Told on every draw, because lines, points and triangles share the pipeline's other settings.
        unsafe { d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, raw); }
        if o.state && !self.settings(o)? { return Ok(()); }
        (o.bind, o.state) = (false, false);
        let index = |g: &mut Self, buffer: u32, wide: bool, offset: u64, count: u64| -> Result<()> {
            let (b, each) = (g.buffer(g.task, buffer)?, if wide { 4 } else { 2 });
            if offset % each != 0 || !b.holds(offset, count.saturating_mul(each)) { fail!("{count} indices at {offset:#x} of a buffer of {:#x} bytes", b.len) }
            unsafe { d.cmd_bind_index_buffer(cmd, b.raw, offset, if wide { vk::IndexType::UINT32 } else { vk::IndexType::UINT16 }); }
            Ok(())
        };
        let told = |g: &mut Self, buffer: u32, offset: u64, len: u64| { let b = g.buffer(g.task, buffer)?; if offset % 4 != 0 || !b.holds(offset, len) { fail!("a draw's numbers at {offset:#x} of a buffer of {:#x} bytes", b.len) } Ok::<_, String>(b.raw) };
        unsafe {
            use vk::PrimitiveTopology as T;
            d.cmd_set_primitive_topology(cmd, [T::POINT_LIST, T::LINE_LIST, T::LINE_STRIP, T::TRIANGLE_LIST, T::TRIANGLE_STRIP][kind as usize]);
            // Metal always starts a new strip at the highest index.
            d.cmd_set_primitive_restart_enable(cmd, matches!(kind, 2 | 4));
            match draw {
                Draw::Plain { start, count, times, first, .. } => { let (start, count, times, first) = (small(start)?, small(count)?, small(times)?, small(first)?); self.start_drawing(o)?; d.cmd_draw(cmd, count, times, start, first); }
                Draw::Indexed { wide, buffer, offset, count, times, base, first, .. } => { index(self, buffer, wide, offset, count)?; let (count, times, base, first) = (small(count)?, small(times)?, i32::try_from(base).map_err(|e| e.to_string())?, small(first)?); self.start_drawing(o)?; d.cmd_draw_indexed(cmd, count, times, 0, base, first); }
                Draw::Told { buffer, offset, .. } => { let raw = told(self, buffer, offset, 16)?; self.start_drawing(o)?; d.cmd_draw_indirect(cmd, raw, offset, 1, 16); }
                Draw::IndexedTold { wide, index: i, index_offset, buffer, offset, .. } => { index(self, i, wide, index_offset, 0)?; let raw = told(self, buffer, offset, 20)?; self.start_drawing(o)?; d.cmd_draw_indexed_indirect(cmd, raw, offset, 1, 20); }
            }
        }
        Ok(())
    }

    fn start_drawing(&mut self, o: &mut Open) -> Result<()> {
        self.begin(o, false)?;
        if o.visible.1 != 0 && self.query.is_none() {
            if self.f.asked == QUERIES { fail!("counting pixels more than {QUERIES} times") }
            let n = self.f.asked;
            self.f.asked += 1;
            self.query = Some((n, o.visible.0));
            // Metal's 1: only whether there were some.
            unsafe { self.v.dev.cmd_begin_query(self.f.cmd, self.f.queries, n, if o.visible.1 == 1 { vk::QueryControlFlags::empty() } else { vk::QueryControlFlags::PRECISE }); }
        }
        Ok(())
    }

    /// The settings that Vulkan can change without a new pipeline. False: nothing can be seen.
    fn settings(&mut self, o: &Open) -> Result<bool> { unsafe {
        let (d, cmd) = (self.v.clone(), self.f.cmd);
        let (l, d) = (&d.limits, &d.dev);
        let g = o.goals.as_ref().unwrap();
        let whole = [g.size[0] as f64, g.size[1] as f64];
        let count = o.viewports.len().max(o.scissors.len()).clamp(1, l.max_viewports as usize);
        let (mut views, mut cuts) = (vec![], vec![]);
        for n in 0..count {
            let [x, y, w, h, near, far] = o.viewports.get(n).copied().unwrap_or([0.0, 0.0, whole[0], whole[1], 0.0, 1.0]);
            let [low, high] = l.viewport_bounds_range.map(|b| b as f64);
            if ![x, y, w, h, near, far].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 || x < low || y < low || x + w > high || y + h > high || w > l.max_viewport_dimensions[0] as f64 || h > l.max_viewport_dimensions[1] as f64 { return Ok(false); }
            // Up is up in Metal's space, but down in Vulkan's.
            views.push(vk::Viewport { x: x as f32, y: (y + h) as f32, width: w as f32, height: -h as f32, min_depth: near.clamp(0.0, 1.0) as f32, max_depth: far.clamp(0.0, 1.0) as f32 });
            let [x, y, w, h] = o.scissors.get(n).copied().unwrap_or([0, 0, g.size[0] as u64, g.size[1] as u64]);
            let (x, y) = (x.min(g.size[0] as u64) as u32, y.min(g.size[1] as u64) as u32);
            cuts.push(vk::Rect2D { offset: vk::Offset2D { x: x as i32, y: y as i32 }, extent: vk::Extent2D { width: w.min((g.size[0] - x) as u64) as u32, height: h.min((g.size[1] - y) as u64) as u32 } });
        }
        let s = if o.depth == 0 { None } else if let Kept::Depth(d) = self.kept(self.task, o.depth)? { Some(d) } else { fail!("something else instead of a depth state") };
        d.cmd_set_viewport_with_count(cmd, &views);
        d.cmd_set_scissor_with_count(cmd, &cuts);
        d.cmd_set_blend_constants(cmd, &o.blend);
        d.cmd_set_cull_mode(cmd, vk::CullModeFlags::from_raw(o.cull.min(2)));
        d.cmd_set_front_face(cmd, if o.front == 0 { vk::FrontFace::CLOCKWISE } else { vk::FrontFace::COUNTER_CLOCKWISE });
        d.cmd_set_line_width(cmd, if o.line >= l.line_width_range[0] && o.line <= l.line_width_range[1] { o.line } else { 1.0 });
        d.cmd_set_depth_bias_enable(cmd, o.bias[..2] != [0.0; 2]);
        d.cmd_set_depth_bias(cmd, o.bias[0], o.bias[2], o.bias[1]);
        d.cmd_set_depth_test_enable(cmd, s.is_some() && g.depth.is_some());
        d.cmd_set_depth_write_enable(cmd, s.is_some_and(|s| s.write));
        d.cmd_set_depth_compare_op(cmd, vk::CompareOp::from_raw(s.map_or(7, |s| s.compare) as i32));
        d.cmd_set_stencil_test_enable(cmd, s.is_some() && g.stencil.is_some());
        for (n, side) in [(0, vk::StencilFaceFlags::FRONT), (1, vk::StencilFaceFlags::BACK)] {
            let a = s.map(|s| if n == 0 { s.front } else { s.back }).unwrap_or(crate::state::Side { compare: 7, ..Default::default() });
            let does = |x: u32| vk::StencilOp::from_raw(x as i32);
            d.cmd_set_stencil_op(cmd, side, does(a.fails), does(a.passes), does(a.depth_fails), vk::CompareOp::from_raw(a.compare as i32));
            d.cmd_set_stencil_compare_mask(cmd, side, a.read);
            d.cmd_set_stencil_write_mask(cmd, side, a.write);
            d.cmd_set_stencil_reference(cmd, side, o.stencil[n]);
        }
        Ok(true)
    } }

    pub fn compute(&mut self, o: &mut Open, what: u32, c: &[u32]) -> Result<()> {
        let s = &mut o.slots[0];
        match what {
            0xcb => s.buffers(c)?,
            0xcc | 0xcd => s.samplers(c, what == 0xcd)?,
            0xce => s.textures(c)?,
            0xcf => s.offset(c)?,
            0xd0 => o.pipeline = c[0],
            0xd3 => { let len = small(long(c[0], c[1]))?; o.room.retain(|r| r.0 != c[2]); if len > 0 { o.room.push((c[2], len)); o.room.sort(); } }
            0xc8 => { let (groups, group) = (three(c)?, three(&c[6..])?); return self.run(o, [0, 1, 2].map(|n| groups[n] as u64 * group[n] as u64), group, None); }
            0xca => { let (threads, group) = (three(c)?, three(&c[6..])?); return self.run(o, threads.map(|t| t as u64), group, None); }
            0xc9 => { let group = three(c)?; return self.run(o, [0; 3], group, Some((c[8], long(c[6], c[7])))); }
            // Everything runs one after the other.
            0xd4..=0xd7 => {}
            0xd1 | 0xd2 => fail!("a kernel that reads corners"),
            _ => fail!("not for computing"),
        }
        Ok(())
    }

    /// Runs a kernel. `told`: the number of groups is in a buffer: its object, offset.
    fn run(&mut self, o: &Open, threads: [u64; 3], group: [u32; 3], told: Option<(u32, u64)>) -> Result<()> {
        let v = self.v.clone();
        let (l, d, cmd) = (&v.limits, &v.dev, self.f.cmd);
        if (0..3).any(|n| group[n] == 0 || group[n] > l.max_compute_work_group_size[n]) || group.iter().map(|&g| g as u64).product::<u64>() > l.max_compute_work_group_invocations as u64 { fail!("groups of {group:?} threads") }
        if o.room.iter().map(|r| r.1 as u64).sum::<u64>() > l.max_compute_shared_memory_size as u64 { fail!("too much group memory") }
        let Kept::Compute(p) = self.kept(self.task, o.pipeline)? else { fail!("something else instead of a pipeline") };
        self.f.hold(&p);
        let made = p.parts().as_ref().map_err(|e| e.clone())?;
        let small3 = |x: [u64; 3]| x.map(|x| x.min(u32::MAX as u64) as u32);
        let go = |g: &mut Self, size: [u32; 3], first: [u32; 3], count: [u32; 3], told: Option<(vk::Buffer, u64)>| -> Result<()> {
            let raw = p.on(size, &o.room)?;
            let groups = [0, 1, 2].map(|n| threads[n].div_ceil(group[n] as u64));
            let (set, table) = g.set(&made.main, &o.slots[0], [small3(threads), group, small3(groups), small3([0, 1, 2].map(|n| first[n] as u64 * group[n] as u64)), first])?;
            g.settle();
            unsafe {
                // shortcut: the number of all threads stays 0, only the groups are known here.
                if let (Some((b, at)), true) = (told, table.0 != vk::Buffer::null()) { d.cmd_copy_buffer(cmd, b, table.0, &[vk::BufferCopy { src_offset: at, dst_offset: table.1 + 288, size: 12 }]); g.unsettled = true; g.settle(); }
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, raw);
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, made.layout, 0, &[set], &[]);
                match told { Some((b, at)) => d.cmd_dispatch_indirect(cmd, b, at), None => d.cmd_dispatch(cmd, count[0], count[1], count[2]) }
            }
            Ok(())
        };
        if let Some((buffer, at)) = told {
            let b = self.buffer(self.task, buffer)?;
            if at % 4 != 0 || !b.holds(at, 12) { fail!("the number of groups at {at:#x} of a buffer of {:#x} bytes", b.len) }
            return go(self, group, [0; 3], [0; 3], Some((b.raw, at)));
        }
        if threads.iter().any(|&t| t.div_ceil(group[0].min(group[1]).min(group[2]) as u64) > 1 << 32) { fail!("{threads:?} threads") }
        let sides: Vec<_> = (0..3).map(|n| parts(threads[n], group[n], l.max_compute_work_group_count[n])).collect();
        if sides.iter().map(|s| s.len()).product::<usize>() > 4096 { fail!("{threads:?} threads in groups of {group:?}") }
        for z in &sides[2] { for y in &sides[1] { for x in &sides[0] { go(self, [x.0, y.0, z.0], [x.2, y.2, z.2], [x.1, y.1, z.1], None)?; } } }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_draws() {
        // As the driver wrote them, with the numbers of `macbench commands`.
        assert_eq!(Draw::read(0x01, &[3, 6 << 16]), Some(Draw::Plain { kind: 3, start: 0, count: 6, times: 1, first: 0 }));
        assert_eq!(Draw::read(0x03, &[5 | 7 << 16, 9 | 4 << 16]), Some(Draw::Plain { kind: 4, start: 5, count: 7, times: 9, first: 0 }));
        assert_eq!(Draw::read(0x0b, &[3 | 1 << 16, 8, 4 | 6 << 16, 2 | 0xfffe << 16, 1]), Some(Draw::Indexed { kind: 3, wide: true, buffer: 8, offset: 4, count: 6, times: 2, base: -2, first: 1 }));
        assert_eq!(Draw::read(0x09, &[4, 1, 4 | 0x200 << 16, 0xffff_0002]), Some(Draw::Indexed { kind: 4, wide: false, buffer: 1, offset: 0x200, count: 4, times: 2, base: 0, first: 0 }));
        assert_eq!(Draw::read(0x0a, &[3, 8, 16, 0, 6, 0, 2, 0, u32::MAX, u32::MAX, 1, 0]), Some(Draw::Indexed { kind: 3, wide: false, buffer: 8, offset: 16, count: 6, times: 2, base: -1, first: 1 }));
        assert_eq!(Draw::read(0x0c, &[0; 15]), None);
        // Every name's shortest content is long enough to be read.
        for what in 0..=0x13 { if let Some((_, least)) = crate::work::name(what) { Draw::read(what, &vec![0; least]); } }
    }

    #[test]
    fn divides_threads() {
        assert_eq!((parts(100, 32, 65535), parts(64, 32, 65535), parts(5, 32, 65535), parts(0, 32, 65535)), (vec![(32, 3, 0), (4, 1, 3)], vec![(32, 2, 0)], vec![(5, 1, 0)], vec![]));
        assert_eq!(parts(70, 10, 3), [(10, 3, 0), (10, 3, 3), (10, 1, 6)]);
    }

    #[test]
    fn slots_have_an_end() {
        let mut s = Slots::default();
        assert!(s.buffers(&[29, 2, 7, 4, 0, 8, 0, 1]).is_ok());
        assert_eq!((s.buffers[29], s.buffers[30]), ((7, 4), (8, 1 << 32)));
        assert!(s.buffers(&[30, 2, 7, 4, 0, 8, 0, 1]).is_err() && s.buffers(&[0, 2, 7, 4, 0]).is_err() && s.buffers(&[u32::MAX, u32::MAX]).is_err() && s.offset(&[31, 0, 0]).is_err());
        assert!(s.textures(&[127, 1, 9]).is_ok() && s.textures(&[127, 2, 9, 9]).is_err() && s.textures(&[u32::MAX, 2, 9, 9]).is_err() && s.textures(&[0, u32::MAX]).is_err());
        assert!(s.samplers(&[15, 1, 3, 0, 0], true).is_ok() && s.samplers(&[16, 1, 3], false).is_err() && s.samplers(&[0, 2, 3], false).is_err());
    }
}
