//! What the Mac's programs want the GPU to do, as the driver writes it into their memory: passes, draws, copies. This only takes it apart. How it was found is in docs/rust-vm-engine-gpu.md.
//! Everything here comes from macOS and can be wrong: what doesn't fit is None.

/// One order for the GPU: a program's task, the buffers and textures that it uses, and where its commands are in the task's memory.
#[derive(Debug, PartialEq)]
pub struct Work { pub task: u32, pub uses: Vec<Use>, pub pieces: Vec<(u64, u64)> }

/// `changed`: the Mac has written to it since the GPU last used it. `written`: the GPU will write to it. `wanted`: the Mac reads it afterwards (Metal's `synchronizeResource`).
#[derive(Debug, PartialEq)]
pub struct Use { pub object: u32, pub changed: bool, pub written: bool, pub wanted: bool }

fn long(low: u32, high: u32) -> u64 { low as u64 | (high as u64) << 32 }

impl Work {
    /// Task, how many are used, how many pieces, 6 words for each that is used, 4 for each piece.
    pub fn read(body: &[u32]) -> Option<Work> {
        let (&[task, uses, pieces], rest) = body.split_first_chunk()?;
        let (uses, pieces) = ((uses as usize).checked_mul(6)?, (pieces as usize).checked_mul(4)?);
        if rest.len() != uses.checked_add(pieces)? { return None; }
        let (uses, pieces) = rest.split_at(uses);
        Some(Work { task, uses: uses.chunks(6).map(|w| Use { object: w[0], changed: w[1] & 1 != 0, written: w[1] & 0x100 != 0, wanted: w[1] & 0x10000 != 0 }).collect(), pieces: pieces.chunks(4).map(|w| (long(w[0], w[1]), long(w[2], w[3]))).collect() })
    }
}

/// What a piece of work is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pass { Render, Compute, Copy }

/// A piece of work and its commands: what, content. A long pass comes in several pieces: `continues` is set in all but the first, `more` in all but the last.
#[derive(Debug, PartialEq)]
pub struct Piece<'a> { pub pass: Pass, pub continues: bool, pub more: bool, pub commands: Vec<(u32, &'a [u32])> }

impl<'a> Piece<'a> {
    /// Its length and pass, then the commands: what, length with these two words, content.
    pub fn read(words: &'a [u32]) -> Option<Piece<'a>> {
        let &[len, flags, ..] = words else { return None };
        let mut rest = words.get(2..whole(len)?)?;
        let pass = match flags & 0xff { 0 => Pass::Render, 1 => Pass::Compute, 2 => Pass::Copy, _ => return None };
        let mut commands = Vec::new();
        while let &[what, len, ..] = rest {
            commands.push((what, rest.get(2..whole(len)?)?));
            rest = &rest[whole(len)?..];
        }
        rest.is_empty().then_some(Piece { pass, continues: flags >> 8 & 0xff != 0, more: flags >> 16 != 0, commands })
    }
}

/// A length in bytes, with its own two words, as words.
fn whole(len: u32) -> Option<usize> { (len >= 8 && len % 4 == 0).then_some(len as usize / 4) }

/// The name of a command inside a piece of work, and the fewest words its content has. None: not known.
pub fn name(what: u32) -> Option<(&'static str, usize)> {
    Some(match what {
        0x00 => ("draw, large", 5),
        0x01 => ("draw", 2),
        0x02 => ("draw instances, large", 7),
        0x03 => ("draw instances", 2),
        0x04 => ("draw instances from, large", 9),
        0x05 => ("draw instances from", 3),
        0x06 => ("draw indexed, large", 6),
        0x07 => ("draw indexed", 3),
        0x08 => ("draw indexed instances, large", 8),
        0x09 => ("draw indexed instances", 4),
        0x0a => ("draw indexed instances from, large", 12),
        0x0b => ("draw indexed instances from", 5),
        0x0c => ("draw patches, large", 12),   // with 15 words: indexed patches
        0x0d => ("draw patches", 4),
        0x0f => ("draw indexed patches", 6),
        0x10 => ("draw, numbers in a buffer", 4),
        0x11 => ("draw indexed, numbers in a buffer", 7),
        0x12 => ("draw patches, numbers in a buffer", 7),
        0x13 => ("draw indexed patches, numbers in a buffer", 10),
        0x16 => ("barrier for objects", 2),
        0x17 => ("barrier", 1),
        0x18 => ("signal fence", 2),
        0x19 => ("wait for fence", 2),
        0x1a => ("start render pass", 146),
        0x65 => ("blend colour", 4),
        0x66 => ("colour store action", 2),
        0x68 => ("depth and stencil state", 1),
        0x69 => ("depth store action", 2),
        0x6b => ("cull mode", 2),
        0x6c => ("depth bias", 3),
        0x6d => ("depth clip mode", 2),
        0x6e => ("fragment buffers", 2),
        0x6f => ("fragment buffer offset", 3),
        0x70 => ("fragment samplers", 2),
        0x71 => ("fragment samplers with levels", 2),
        0x72 => ("fragment textures", 2),
        0x73 => ("front winding", 2),
        0x74 => ("render pipeline", 1),
        0x75 => ("scissor", 8),
        0x76 => ("scissors", 2),
        0x77 => ("stencil reference", 2),
        0x78 => ("stencil store action", 2),
        0x7a => ("patch factors", 5),
        0x7b => ("patch factor scale", 1),
        0x7c => ("fill mode", 2),
        0x7d => ("vertex buffers", 2),
        0x7e => ("vertex buffer offset", 3),
        0x7f => ("vertex samplers", 2),
        0x80 => ("vertex samplers with levels", 2),
        0x81 => ("vertex textures", 2),
        0x82 => ("viewport", 12),
        0x83 => ("viewports", 1),
        0x84 => ("visibility", 4),
        0x85 => ("texture barrier", 0),
        0x87 => ("use objects", 2),
        0x88 => ("line width", 1),
        0x89 => ("use objects in stages", 2),
        0xc8 => ("compute groups", 12),
        0xc9 => ("compute groups, numbers in a buffer", 9),
        0xca => ("compute threads", 12),
        0xcb => ("compute buffers", 2),
        0xcc => ("compute samplers", 2),
        0xcd => ("compute samplers with levels", 2),
        0xce => ("compute textures", 2),
        0xcf => ("compute buffer offset", 3),
        0xd0 => ("compute pipeline", 1),
        0xd1 => ("compute stage-in region", 12),
        0xd2 => ("compute stage-in region from a buffer", 3),
        0xd3 => ("group memory", 3),
        0xd4 => ("compute signal fence", 1),
        0xd5 => ("compute wait for fence", 1),
        0xd6 => ("compute barrier for objects", 1),
        0xd7 => ("compute barrier", 1),
        0x12c => ("copy buffer to texture", 22),
        0x12d => ("copy buffer to buffer", 8),
        0x12e => ("copy texture to buffer", 22),
        0x12f => ("copy texture to texture", 22),
        0x132 => ("fill buffer", 6),
        0x133 => ("make mipmaps", 1),
        0x134 => ("ready texture for the processor", 1),
        0x135 => ("ready texture for the GPU", 1),
        0x136 => ("ready slice for the processor", 2),
        0x137 => ("ready slice for the GPU", 2),
        0x13c => ("copy signal fence", 1),
        0x13d => ("copy wait for fence", 1),
        0x13e => ("copy slices", 5),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_order() {
        // As the driver wrote it: a pass into texture 4 that reads buffer 0x17, just changed by the program, in two pieces.
        let body = [3, 2, 2, 4, 0x100, 0, 0, 0, 0, 0x17, 0x10001, 0, 0, 0, 0, 0x1432000, 0, 0x1fff4, 0, 0x1552000, 1, 0x28, 0u32];
        let uses = vec![Use { object: 4, changed: false, written: true, wanted: false }, Use { object: 0x17, changed: true, written: false, wanted: true }];
        assert_eq!(Work::read(&body), Some(Work { task: 3, uses, pieces: vec![(0x1432000, 0x1fff4), (0x1_0155_2000, 0x28)] }));
        assert_eq!(Work::read(&[3, 0, 0]), Some(Work { task: 3, uses: vec![], pieces: vec![] }));
        for wrong in [&body[..22], &body[..2], &[3, u32::MAX, 1], &[3, 0, u32::MAX]] { assert_eq!(Work::read(wrong), None); }
    }

    #[test]
    fn takes_a_piece_apart() {
        // A fill of 4 bytes with 1, a fence.
        let piece = [52, 2, 0x132, 32, 3, 0x123, 0, 4, 0, 1, 0x13c, 12, 9u32];
        let commands = vec![(0x132, &[3, 0x123, 0, 4, 0, 1][..]), (0x13c, &[9])];
        assert_eq!(Piece::read(&piece), Some(Piece { pass: Pass::Copy, continues: false, more: false, commands: commands.clone() }));
        assert!(commands.iter().all(|(what, content)| content.len() >= name(*what).unwrap().1));
        // The first, a middle and the last piece of a long pass.
        for (flags, continues, more) in [(0x10000, false, true), (0x10100, true, true), (0x100, true, false)] { assert_eq!(Piece::read(&[8, flags]), Some(Piece { pass: Pass::Render, continues, more, commands: vec![] })); }
        // Cut off, a length of 0, of less than itself, past the end, an unknown pass.
        for wrong in [&piece[..12], &[52, 2], &[16, 0, 1, 0], &[16, 0, 1, 4], &[16, 0, 1, 12], &[12, 0, 1], &[8, 3], &[4, 0], &[0, 0], &[8], &[]] { assert_eq!(Piece::read(wrong), None, "{wrong:?}"); }
    }
}
