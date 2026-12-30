//! The Mac's objects for the GPU as the driver describes them: buffers, textures, samplers, pipelines. How this was found is in docs/rust-vm-engine-gpu.md.
//! Everything here comes from macOS and can be wrong: what doesn't fit is None.

/// A buffer, texture, shader, pipeline and so on, as the driver describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Object { pub kind: u8, pub about: Vec<u8> }

pub fn words(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ { bytes.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())) }
pub fn long(low: u32, high: u32) -> u64 { low as u64 | (high as u64) << 32 }

/// `at`: address in the task's memory. Both are whole pages. `private`: the GPU has its own copy, as for Metal's private and managed storage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Buffer { pub at: u64, pub len: u64, pub private: bool }

/// Metal's description of a texture. `kind` is Metal's texture type. `layers`: slices, 6 for each cube.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Texture { pub kind: u8, pub format: u16, pub usage: u8, pub size: [u32; 3], pub levels: u32, pub samples: u32, pub layers: u32, pub private: bool }

/// Where one level is in the memory of a slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level { pub offset: u64, pub line: u64, pub size: [u32; 3] }

/// How a texture lies in the task's memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout { pub at: u64, pub len: u64, pub offset: u64, pub slice: u64, pub levels: Vec<Level> }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View { pub texture: u32, pub format: u16, pub kind: u8, pub levels: (u32, u32), pub slices: (u32, u32) }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sampler { pub bits: u32, pub lowest: f32, pub highest: f32 }

/// One side of the stencil test, with Metal's numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Side { pub compare: u32, pub fails: u32, pub depth_fails: u32, pub passes: u32, pub read: u32, pub write: u32 }
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Depth { pub compare: u32, pub write: bool, pub front: Side, pub back: Side }

/// A picture that programs share, in task 0. `line`: bytes per line.
#[derive(Clone, Debug, PartialEq)]
/// `offset`: where this plane starts.
pub struct Picture { pub at: u64, pub len: u64, pub offset: u64, pub size: [u32; 2], pub line: u64 }

pub enum Thing {
    Buffer(Buffer),
    Texture(Texture, Layout),
    /// On a shared picture: its object in task 0.
    Shared(Texture, u32, u32),
    /// On a buffer: its object, offset, bytes per line.
    OnBuffer(Texture, u32, u64, u64),
    View(View),
    Sampler(Sampler),
    Depth(Depth),
    /// Where its `metallib` is in the task's memory.
    Shader(u64, u64),
    Compute(Vec<u8>),
    Render(Vec<u8>),
    Fence,
}

impl Texture {
    fn read(w: &[u32]) -> Option<Texture> {
        let &[what, width, height, depth, counts, more, ..] = w else { return None };
        let (kind, options) = ((what & 15) as u8, more >> 16);
        let layers = (more & 0xffff).checked_mul(if matches!(kind, 5 | 6) { 6 } else { 1 })?;
        let t = Texture { kind, format: (what >> 16) as u16, usage: (what >> 8) as u8, size: [width, height, depth], levels: counts & 0xffff, samples: counts >> 16, layers, private: options >> 4 & 15 == 2 };
        (t.size.iter().all(|s| (1..=16384).contains(s)) && (1..=15).contains(&t.levels) && (1..=2048).contains(&t.layers) && [1, 2, 4, 8].contains(&t.samples) && kind <= 9).then_some(t)
    }
}

impl Object {
    pub fn buffer(&self) -> Option<Buffer> { if let Some(Thing::Buffer(b)) = self.read() { Some(b) } else { None } }

    /// A plane of a shared picture. Most have only one, 0; a video's brightness and colours are two.
    pub fn picture(&self, plane: u32) -> Option<Picture> {
        let w: Vec<u32> = words(&self.about).collect();
        let (&[low, high, page, _name, planes], each) = w.split_first_chunk::<5>()?;
        let &[offset, width, height, line] = each.chunks_exact(4).take(planes as usize).nth(plane as usize)? else { return None };
        (self.kind == 4 && (1..=16384).contains(&width) && (1..=16384).contains(&height)).then_some(Picture { at: (page as u64) << 12, len: long(low, high), offset: offset as u64, size: [width, height], line: line as u64 & 0xff_ffff })   // above that: bytes per pixel
    }

    pub fn read(&self) -> Option<Thing> {
        let w: Vec<u32> = words(&self.about).collect();
        Some(match self.kind {
            1 => { let &[low, high, page, private] = &w[..] else { return None }; Thing::Buffer(Buffer { at: (page as u64) << 12, len: long(low, high), private: private & 1 != 0 }) }
            2 | 3 => {
                let &[low, high, page, counts, from_low, from_high, slice_low, slice_high, _block, ref rest @ ..] = &w[..] else { return None };
                let levels = (counts & 0x3fff) as usize;   // the 2 bits above that: a cube, compressed
                let (each, record) = rest.split_at_checked(levels.checked_mul(9)?)?;
                let texture = Texture::read(record.get(3..)?)?;
                if texture.levels as usize != levels || record[0] != 1 { return None; }
                let levels = each.chunks(9).map(|l| Level { offset: long(l[0], l[1]), line: long(l[4], l[5]), size: [l[6], l[7], l[8]] }).collect();
                Thing::Texture(texture, Layout { at: (page as u64) << 12, len: long(low, high), offset: long(from_low, from_high), slice: long(slice_low, slice_high), levels })
            }
            5 => Thing::Shared(Texture::read(w.get(5..)?)?, *w.first()?, w.get(13).copied().unwrap_or(0)),
            6 => { let &[low, high, len, ..] = &w[..] else { return None }; Thing::Shader(long(low, high), len as u64) }
            7 | 8 => {
                let (what, content) = (*w.first()?, w.get(3..)?);
                match (what, content) {
                    (8, &[texture, how, first, _, levels, _, slice, _, slices, ..]) => Thing::View(View { texture, format: how as u16, kind: (how >> 16) as u8, levels: (first, levels), slices: (slice, slices) }),
                    (9, &[buffer, offset, offset_high, line, line_high, ref texture @ ..]) => Thing::OnBuffer(Texture::read(texture)?, buffer, long(offset, offset_high), long(line, line_high)),
                    (3, &[bits, _, lowest, highest, ..]) => Thing::Sampler(Sampler { bits, lowest: f32::from_bits(lowest), highest: f32::from_bits(highest) }),
                    (4, &[bits, a, ar, aw, b, br, bw, ..]) => { let side = |s: u32, read, write| Side { compare: s & 7, fails: s >> 3 & 7, depth_fails: s >> 6 & 7, passes: s >> 9 & 7, read, write }; Thing::Depth(Depth { compare: bits & 7, write: bits & 8 != 0, front: side(a, ar, aw), back: side(b, br, bw) }) }
                    (0xb | 0xe, _) => { let b = self.about.get(12..)?.to_vec(); if what == 0xb { Thing::Compute(b) } else { Thing::Render(b) } }
                    (0xd, _) => Thing::Fence,
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}

/// A pipeline's structure: how many fields, then for each its number, its size (4) and its value. For what is inside and for lists the value is the distance from this structure's start.
#[derive(Clone, Copy)]
pub struct Fields<'a> { all: &'a [u8], at: usize }
impl<'a> Fields<'a> {
    /// The length comes first.
    pub fn new(all: &'a [u8]) -> Option<Fields<'a>> { let len = u32::from_le_bytes(all.get(..4)?.try_into().ok()?) as usize; Some(Fields { all: all.get(..len.checked_add(4)?.min(all.len()))?, at: 4 }) }
    fn word(&self, at: usize) -> Option<u32> { Some(u32::from_le_bytes(self.all.get(at..at.checked_add(4)?)?.try_into().ok()?)) }
    pub fn get(&self, number: u8) -> Option<u32> {
        let fields = self.all.get(self.at + 1..)?;
        fields.chunks_exact(6).take(*self.all.get(self.at)? as usize).find(|f| f[0] == number && f[1] == 4).map(|f| u32::from_le_bytes(f[2..].try_into().unwrap()))
    }
    pub fn or(&self, number: u8, usual: u32) -> u32 { self.get(number).unwrap_or(usual) }
    pub fn inside(&self, number: u8) -> Option<Fields<'a>> { Some(Fields { all: self.all, at: self.at.checked_add(self.get(number)? as usize)? }) }
    /// A list is a count, then for each entry the distance from the list's start.
    pub fn list(&self, number: u8) -> Vec<Fields<'a>> {
        let Some(list) = self.inside(number).map(|f| f.at) else { return vec![] };
        let count = self.word(list).unwrap_or(0).min(64) as usize;
        (0..count).map_while(|n| Some(Fields { all: self.all, at: list.checked_add(self.word(list + 4 + n * 4)? as usize)? })).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(kind: u8, about: &[u32]) -> Object { Object { kind, about: about.iter().flat_map(|w| w.to_le_bytes()).collect() } }

    #[test]
    fn reads_pictures_with_planes() {
        // As the driver wrote them: 3840 x 2160 with brightness and colours apart, and the texture for the colours.
        let o = object(4, &[0x1e00000, 0, 0x96bc, 0x34343466, 2, 0, 0xf00, 0x870, 0x1001000, 0xa00000, 0xf00, 0x870, 0x2002000]);
        let plane = |n| o.picture(n).map(|p| (p.at, p.len, p.offset, p.size, p.line));
        assert_eq!([plane(0), plane(1), plane(2)], [Some((0x96bc000, 0x1e00000, 0, [3840, 2160], 0x1000)), Some((0x96bc000, 0x1e00000, 0xa00000, [3840, 2160], 0x2000)), None]);
        let Some(Thing::Shared(t, 6, 1)) = object(5, &[6, 0, 0xc, 0x30, 0x22, 0x170242, 0xf00, 0x870, 1, 0x10001, 0x100001, 0, 0, 1]).read() else { panic!() };
        assert_eq!((t.format, t.size), (23, [3840, 2160, 1]));
    }

    #[test]
    fn reads_textures() {
        // As the driver wrote them: the second of the tiles of a picture of 1920 x 1080, and one with 3 levels.
        let tile = [0x7e9000, 0, 0xa39, 0x10001, 0x1000, 0, 0x780000, 0, 0x4010101, 0, 0, 0x780000, 0, 0x1e00, 0, 0x380, 0x400, 1, 1, 0x2c, 0x11, 0x500542, 0x380, 0x400, 1, 0x10001, 0x100001, 0, 0];
        let Some(Thing::Texture(t, l)) = object(3, &tile).read() else { panic!() };
        assert_eq!(t, Texture { kind: 2, format: 80, usage: 5, size: [0x380, 0x400, 1], levels: 1, samples: 1, layers: 1, private: false });
        assert_eq!(l, Layout { at: 0xa39000, len: 0x7e9000, offset: 0x1000, slice: 0x780000, levels: vec![Level { offset: 0, line: 0x1e00, size: [0x380, 0x400, 1] }] });
        assert!(object(2, &tile[..28]).read().is_some() && object(2, &tile[..20]).read().is_none() && object(2, &tile[..12]).read().is_none());
        // A cube, and one in blocks of 4 x 4.
        let cube = [0x18000, 0, 0x183f, 0x14001, 0, 0, 0x4000, 0, 0x4010101, 0, 0, 0x4000, 0, 0x100, 0, 0x40, 0x40, 1, 1, 0x2c, 0x1f, 0x500545, 0x40, 0x40, 1, 0x10001, 0x200001, 0, 0];
        let blocks = [0x1000, 0, 0x1475, 0x18001, 0, 0, 0x400, 0, 0x8010404, 0, 0, 0x400, 0, 0x80, 0, 0x40, 0x20, 1, 1, 0x2c, 0x21, 0x820542, 0x40, 0x20, 1, 0x10001, 0x200001, 0, 0];
        for (w, kind, format, layers, slice, line) in [(cube, 5, 80, 6, 0x4000, 0x100), (blocks, 2, 130, 1, 0x400, 0x80)] {
            let Some(Thing::Texture(t, l)) = object(2, &w).read() else { panic!("kind {kind}") };
            assert_eq!((t.kind, t.format, t.layers, l.slice, l.levels[0].line), (kind, format, layers, slice, line));
        }
        for (at, wrong) in [(3, 0xffff), (22, 0), (22, 1 << 20), (25, 0x30001), (25, 0x10000)] { let mut w = tile; w[at] = wrong; assert!(object(2, &w).read().is_none(), "word {at}"); }
    }

    #[test]
    fn reads_a_pipeline() {
        // As the driver wrote it: vertex function 0x15, fragment function 0x14, 3 attributes, 3 buffers, one target.
        let w = [0xc9, 0x1c040304, 0x8000000, 0xa804, 0x15040100, 0x2000000, 0x1404, 0, 0x10040002, 0x1000000, 0x5404, 0, 3, 0x10, 0x1d, 0x30, 0x40002, 0x1000000, 0x1d04, 0x4000300, 1, 0x1d0401, 0x4020000, 8, 0x2040003, 0x1000000, 0x1c04, 0x10040200, 0, 3, 0x10, 0x1d, 0x2a, 0x40002, 0x3000000, 0x1804, 0x4000200, 0, 0x180403, 0x20000, 4, 0x18040300, 0, 1, 8, 0x40004, 0x1000000, 0x5004, 0x5040400, 0x7000000, 0x504, 0u32];
        let b: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let f = Fields::new(&b).unwrap();
        assert_eq!((f.get(1), f.get(2), f.get(9)), (Some(0x15), Some(0x14), None));
        let layout = f.inside(3).unwrap();
        assert_eq!(layout.list(0).iter().map(|a| [0, 1, 2, 3].map(|n| a.or(n, 0))).collect::<Vec<_>>(), [[0, 0x1d, 0, 0], [1, 0x1d, 8, 0], [2, 0x1c, 0x10, 0]]);
        assert_eq!(layout.list(1).iter().map(|a| [0, 3].map(|n| a.or(n, 0))).collect::<Vec<_>>(), [[0, 0x18]; 3]);   // the same buffer again for each attribute
        assert_eq!(f.list(8).iter().map(|a| [0, 1, 4, 7].map(|n| a.or(n, 9))).collect::<Vec<_>>(), [[0, 0x50, 5, 5]]);
        for n in 0..b.len() { if let Some(f) = Fields::new(&b[..n]) { for e in f.list(8).into_iter().chain(f.inside(3).into_iter().flat_map(|l| l.list(0))) { e.get(200); } } }   // cut off anywhere
        assert!(Fields::new(&[0xff; 64]).unwrap().list(8).is_empty());
    }

    #[test]
    fn reads_states() {
        assert!(matches!(object(7, &[3, 0x24, 9, 0xa2000005, 0, 0, 0x7f7fffff, 0, 0]).read(), Some(Thing::Sampler(Sampler { bits: 0xa2000005, .. }))));
        let Some(Thing::Depth(d)) = object(7, &[4, 0x28, 0x23, 0x37, 0x205, 0x5a, 0x6b, 7, u32::MAX, u32::MAX]).read() else { panic!() };
        assert_eq!((d.compare, d.write, d.front, d.back.compare), (7, false, Side { compare: 5, passes: 1, read: 0x5a, write: 0x6b, ..Default::default() }, 7));
        assert_eq!(object(1, &[0x3000, 0, 0x101, 1]).buffer(), Some(Buffer { at: 0x101000, len: 0x3000, private: true }));
        assert_eq!((object(1, &[0; 3]).buffer(), object(2, &[0; 4]).buffer()), (None, None));
        assert!(object(7, &[]).read().is_none() && object(7, &[3, 0x24, 9]).read().is_none() && object(99, &[0; 40]).read().is_none());
    }
}
