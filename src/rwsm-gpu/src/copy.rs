//! Copies between buffers and textures, fills and mipmaps.
use crate::formats::Format;
use crate::render::{Go, Seen};
use crate::state::long;
use crate::vulkan::GENERAL;
use crate::{fail, Result};
use ash::vk;

/// Three numbers of 8 bytes, as small as Vulkan's.
pub fn three(w: &[u32]) -> Result<[u32; 3]> { if [1, 3, 5].iter().all(|&n| w[n] == 0) { Ok([w[0], w[2], w[4]]) } else { fail!("a size of more than 32 bits") } }
/// slice / level
fn place(w: u32) -> (u32, u32) { (w & 0xffff, w >> 16) }

/// A part of a texture and where it is in a buffer of `len` bytes. `line` and `picture` are bytes, 0: no gaps. `all`: the size of the level. Vulkan never sees what isn't inside both.
#[allow(clippy::too_many_arguments)]
pub fn region(f: &Format, aspect: vk::ImageAspectFlags, len: u64, offset: u64, line: u64, picture: u64, level: u32, slice: u32, origin: [u32; 3], size: [u32; 3], all: [u32; 3]) -> Result<vk::BufferImageCopy> {
    use vk::ImageAspectFlags as A;
    // Depth and stencil of one texture are copied one by one.
    let bytes = match (aspect, f.aspect() == A::DEPTH | A::STENCIL) { (A::DEPTH, true) => 4, (A::STENCIL, true) => 1, (a, _) if a == f.aspect() && a.as_raw().is_power_of_two() => f.bytes as u64, _ => fail!("a copy of {aspect:?} of a texture of format {:?}", f.vk) };
    let block = [f.block[0], f.block[1], 1];
    // The last block of a small level is larger than the level.
    let fits = (0..3).all(|n| size[n] > 0 && origin[n] % block[n] == 0 && origin[n].checked_add(size[n]).is_some_and(|end| end <= all[n].next_multiple_of(block[n]) && (end >= all[n] || end % block[n] == 0)));
    if !fits { fail!("a copy of {size:?} at {origin:?} of a level of {all:?}") }
    let (wide, rows) = (size[0].div_ceil(block[0]) as u64 * bytes, size[1].div_ceil(block[1]) as u64);
    let line = if line == 0 { wide } else { line };
    if line < wide && rows * size[2] as u64 > 1 || line % bytes != 0 || line > 1 << 30 { fail!("lines of {line} bytes for {} pixels of format {:?}", size[0], f.vk) }
    let line = line.max(wide);
    let picture = if picture == 0 || size[2] == 1 { line * rows } else { picture };
    if picture % line != 0 || picture / line < rows || picture / line * block[1] as u64 > u32::MAX as u64 { fail!("pictures of {picture} bytes with lines of {line}") }
    if offset % if f.aspect() == A::COLOR { bytes } else { 4 } != 0 { fail!("a texture at {offset:#x} in a buffer") }
    let need = picture.checked_mul(size[2] as u64 - 1).and_then(|n| n.checked_add(line * (rows - 1) + wide)?.checked_add(offset));
    if need.is_none_or(|n| n > len) { fail!("a copy that needs {need:x?} of {len:#x} bytes") }
    let extent = [0, 1, 2].map(|n| size[n].min(all[n] - origin[n]));
    Ok(vk::BufferImageCopy { buffer_offset: offset, buffer_row_length: (line / bytes) as u32 * block[0], buffer_image_height: (picture / line) as u32 * block[1],
        image_subresource: vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: level, base_array_layer: slice, layer_count: 1 },
        image_offset: vk::Offset3D { x: origin[0] as i32, y: origin[1] as i32, z: origin[2] as i32 }, image_extent: vk::Extent3D { width: extent[0], height: extent[1], depth: extent[2] } })
}

impl Go<'_> {
    /// Slice and level of what a command names, in the whole texture.
    fn inside(&self, s: &Seen, (slice, level): (u32, u32)) -> Result<(u32, u32)> { if slice < s.slices.1 && level < s.levels.1 { Ok((s.slices.0 + slice, s.levels.0 + level)) } else { fail!("slice {slice}, level {level} of a texture with {} and {}", s.slices.1, s.levels.1) } }

    pub fn copy(&mut self, what: u32, c: &[u32]) -> Result<()> {
        use vk::ImageAspectFlags as A;
        let (d, cmd) = (self.v.clone(), self.f.cmd);
        let d = &d.dev;
        match what {
            // Buffer to texture and back.
            0x12c | 0x12e => {
                let to = what == 0x12c;
                let (buffer, texture) = if to { (c[0], c[1]) } else { (c[1], c[0]) };
                let (offset, line, picture, size, origin) = if to { (&c[2..], &c[4..], &c[6..], three(&c[8..])?, three(&c[14..])?) } else { (&c[14..], &c[16..], &c[18..], three(&c[8..])?, three(&c[2..])?) };
                let (b, s) = (self.buffer(self.task, buffer)?, self.texture(texture)?);
                let (slice, level) = self.inside(&s, place(c[20]))?;
                let i = &s.pic.image;
                // Options: 1 only the depth, 2 only the stencil.
                let aspect = match (i.format.aspect(), c[21] & 3) { (a, 1) if a.contains(A::DEPTH) => A::DEPTH, (a, 2) if a.contains(A::STENCIL) => A::STENCIL, _ => i.format.seen() };
                if i.about.samples > 1 { fail!("a texture with several samples") }
                let r = [region(&i.format, aspect, b.len, long(offset[0], offset[1]), long(line[0], line[1]), long(picture[0], picture[1]), level, slice, origin, size, i.size(level))?];
                self.settle();
                unsafe { if to { d.cmd_copy_buffer_to_image(cmd, b.raw, i.raw, GENERAL, &r); } else { d.cmd_copy_image_to_buffer(cmd, i.raw, GENERAL, b.raw, &r); } }
                if to { self.writes(&s); }
            }
            0x12d => {
                let (from, to, at, into, len) = (self.buffer(self.task, c[0])?, self.buffer(self.task, c[1])?, long(c[2], c[3]), long(c[4], c[5]), long(c[6], c[7]));
                if len == 0 { return Ok(()); }
                if !from.holds(at, len) || !to.holds(into, len) { fail!("{len:#x} bytes from {at:#x} to {into:#x} of buffers of {:#x} and {:#x}", from.len, to.len) }
                if from.raw == to.raw && at < into + len && into < at + len { fail!("{len:#x} bytes from {at:#x} to {into:#x} of the same buffer") }
                self.settle();
                unsafe { d.cmd_copy_buffer(cmd, from.raw, to.raw, &[vk::BufferCopy { src_offset: at, dst_offset: into, size: len }]); }
            }
            // Texture to texture: a part of a slice, or whole slices.
            0x12f | 0x13e => {
                let (from, to) = (self.texture(c[0])?, self.texture(c[1])?);
                let (a, b) = (&from.pic.image, &to.pic.image);
                if (a.format.bytes, a.format.block, a.format.aspect()) != (b.format.bytes, b.format.block, b.format.aspect()) || a.about.samples != b.about.samples { fail!("from format {:?} to {:?}, {} to {} samples", a.format.vk, b.format.vk, a.about.samples, b.about.samples) }
                let mut all = vec![];
                let mut one = |at: (u32, u32), origin: [u32; 3], into: (u32, u32), origin2: [u32; 3], size: [u32; 3]| {
                    // region() knows what is inside a level; the buffer that it thinks of is as large as needed.
                    let part = |i: &crate::vulkan::Image, (slice, level): (u32, u32), origin| region(&crate::formats::Format { vk: vk::Format::UNDEFINED, ..i.format }, A::COLOR, u64::MAX, 0, 0, 0, level, slice, origin, size, i.size(level));
                    let (x, y) = (part(a, at, origin)?, part(b, into, origin2)?);
                    let whole = |mut l: vk::ImageSubresourceLayers| { l.aspect_mask = a.format.aspect(); l };
                    all.push(vk::ImageCopy { src_subresource: whole(x.image_subresource), src_offset: x.image_offset, dst_subresource: whole(y.image_subresource), dst_offset: y.image_offset, extent: x.image_extent });
                    Ok::<_, String>(())
                };
                if what == 0x12f { one(self.inside(&from, place(c[20]))?, three(&c[2..])?, self.inside(&to, place(c[21]))?, three(&c[14..])?, three(&c[8..])?)?; }
                else {
                    let ((s, l), (s2, l2), (slices, levels)) = (place(c[2]), place(c[3]), place(c[4]));
                    for level in 0..levels { for slice in 0..slices { let at = self.inside(&from, (s + slice, l + level))?; one(at, [0; 3], self.inside(&to, (s2 + slice, l2 + level))?, [0; 3], a.size(at.1))?; } }
                }
                if all.is_empty() { return Ok(()); }
                let hit = |x: &vk::ImageCopy, y: &vk::ImageCopy| { let ((a, b), e, f) = ((x.src_offset, y.dst_offset), x.extent, y.extent); (x.src_subresource.mip_level, x.src_subresource.base_array_layer) == (y.dst_subresource.mip_level, y.dst_subresource.base_array_layer) && [(a.x, e.width, b.x, f.width), (a.y, e.height, b.y, f.height), (a.z, e.depth, b.z, f.depth)].iter().all(|&(a, l, b, m)| a < b + m as i32 && b < a + l as i32) };
                if a.raw == b.raw && all.iter().any(|x| all.iter().any(|y| hit(x, y))) { fail!("a texture into itself") }
                self.settle();
                unsafe { d.cmd_copy_image(cmd, a.raw, GENERAL, b.raw, GENERAL, &all); }
                self.writes(&to);
            }
            0x132 => {
                let (b, at, len) = (self.buffer(self.task, c[0])?, long(c[1], c[2]), long(c[3], c[4]));
                if !b.holds(at, len) { fail!("{len:#x} bytes at {at:#x} of a buffer of {:#x}", b.len) }
                self.settle();
                // Vulkan fills only groups of 4 bytes; the ends are copied.
                let (first, end) = (at.next_multiple_of(4).min(at + len), at + len);
                let last = (end & !3).max(first);
                if last > first { unsafe { d.cmd_fill_buffer(cmd, b.raw, first, last - first, (c[5] & 0xff) * 0x01010101); } }
                let ends: Vec<_> = [(at, first - at), (last, end - last)].into_iter().filter(|e| e.1 > 0).collect();
                if !ends.is_empty() {
                    let (raw, from) = self.f.put(&[c[5] as u8; 4])?;
                    let parts: Vec<_> = ends.iter().map(|e| vk::BufferCopy { src_offset: from, dst_offset: e.0, size: e.1 }).collect();
                    unsafe { d.cmd_copy_buffer(cmd, raw, b.raw, &parts); }
                }
            }
            0x133 => {
                let s = self.texture(c[0])?;
                let i = &s.pic.image;
                use vk::FormatFeatureFlags as Can;
                let can = self.v.can(i.format.vk);
                if !can.contains(Can::BLIT_SRC | Can::BLIT_DST) || i.about.samples > 1 { fail!("mipmaps of format {:?}", i.format.vk) }
                let filter = if can.contains(Can::SAMPLED_IMAGE_FILTER_LINEAR) && i.format.aspect() == A::COLOR { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
                let place = |level| vk::ImageSubresourceLayers { aspect_mask: i.format.aspect(), mip_level: level, base_array_layer: s.slices.0, layer_count: s.slices.1 };
                let end = |level| { let [x, y, z] = i.size(level).map(|n| n as i32); [vk::Offset3D::default(), vk::Offset3D { x, y, z }] };
                for level in s.levels.0 + 1..s.levels.0 + s.levels.1 {
                    self.unsettled = true; self.settle();
                    unsafe { d.cmd_blit_image(cmd, i.raw, GENERAL, i.raw, GENERAL, &[vk::ImageBlit { src_subresource: place(level - 1), src_offsets: end(level - 1), dst_subresource: place(level), dst_offsets: end(level) }], filter); }
                }
                self.writes(&s);
            }
            // The order of textures in memory is Vulkan's business, and everything runs in order.
            0x134..=0x137 | 0x13c | 0x13d => {}
            _ => fail!("not a copy"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::format;

    #[test]
    fn lets_only_through_what_is_inside() {
        let bgra = format(80).unwrap();
        let flat = |len, offset, line, origin, size| region(&bgra, vk::ImageAspectFlags::COLOR, len, offset, line, 0, 0, 0, origin, size, [64, 32, 1]).map(|r| (r.buffer_offset, r.buffer_row_length, r.buffer_image_height));
        assert_eq!(flat(8192, 0, 0, [0; 3], [64, 32, 1]), Ok((0, 64, 32)));
        // The last line ends with its last pixel: that is how the tiles of a picture lie in it.
        assert_eq!(flat(16 + 512 * 31 + 256, 16, 512, [0; 3], [64, 32, 1]), Ok((16, 128, 32)));
        assert!(flat(16 + 512 * 31 + 255, 16, 512, [0; 3], [64, 32, 1]).is_err());
        for (len, offset, line, origin, size) in [(8191, 0, 0, [0; 3], [64, 32, 1]), (8192, 4, 0, [0; 3], [64, 32, 1]), (99999, 2, 0, [0; 3], [1; 3]), (99999, 0, 258, [0; 3], [64, 32, 1]), (99999, 0, 252, [0; 3], [64, 32, 1]), (99999, 0, 0, [1, 0, 0], [64, 32, 1]), (99999, 0, 0, [0, 0, 1], [1; 3]), (99999, 0, 0, [u32::MAX, 0, 0], [2, 1, 1]), (99999, 0, 0, [0; 3], [0, 1, 1]), (u64::MAX, u64::MAX - 3, 0, [0; 3], [64, 32, 1]), (u64::MAX, 0, u64::MAX - 3, [0; 3], [64, 32, 1])] { assert!(flat(len, offset, line, origin, size).is_err(), "{len} {offset} {line} {origin:?} {size:?}"); }
        // Blocks: the level of 2 x 2 pixels has one whole block, and Metal may name either size.
        let bc1 = format(130).unwrap();
        for size in [[2, 2, 1], [4, 4, 1]] { let r = region(&bc1, vk::ImageAspectFlags::COLOR, 8, 0, 8, 8, 5, 0, [0; 3], size, [2, 2, 1]).unwrap(); assert_eq!((r.image_extent.width, r.buffer_row_length), (2, 4)); }
        assert!(region(&bc1, vk::ImageAspectFlags::COLOR, 99, 0, 0, 0, 0, 0, [2, 0, 0], [2, 4, 1], [16, 16, 1]).is_err());
        // Pictures of a solid texture, and the parts of depth with stencil.
        assert!(region(&bgra, vk::ImageAspectFlags::COLOR, 48, 0, 8, 16, 0, 0, [0; 3], [2, 2, 3], [2, 2, 4]).is_ok() && region(&bgra, vk::ImageAspectFlags::COLOR, 47, 0, 8, 16, 0, 0, [0; 3], [2, 2, 3], [2, 2, 4]).is_err());
        let both = format(260).unwrap();
        assert!(region(&both, vk::ImageAspectFlags::STENCIL, 4, 0, 2, 0, 0, 0, [0; 3], [2, 2, 1], [2, 2, 1]).is_ok() && region(&both, both.aspect(), 99, 0, 0, 0, 0, 0, [0; 3], [2, 2, 1], [2, 2, 1]).is_err());
        assert_eq!((three(&[1, 0, 2, 0, 3, 0]), three(&[1, 0, 2, 1, 3, 0]).is_err()), (Ok([1, 2, 3]), true));
    }
}
