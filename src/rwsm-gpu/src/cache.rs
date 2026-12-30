//! Keeps translated shaders on disk, so that each is translated once. A file's name comes from the shader and the translator's own source: with another translator nothing old fits.
//! shortcut: nothing is ever removed, so the folder grows with each new version. Clear it when that gets to hundreds of MB.
use crate::{Binding, Dim, Numbers, Result, Shader, Stage, Texture};
use std::path::{Path, PathBuf};

const VERSION: u64 = {
    let sources: [&[u8]; 9] = [include_bytes!("air.rs"), include_bytes!("bits.rs"), include_bytes!("cache.rs"), include_bytes!("flat.rs"), include_bytes!("library.rs"), include_bytes!("memory.rs"), include_bytes!("module.rs"), include_bytes!("spirv.rs"), include_bytes!("translate.rs")];
    fnv(include_bytes!("tree.rs"), { let (mut h, mut n) = (FNV, 0); while n < sources.len() { h = fnv(sources[n], h); n += 1; } h })
};
const FNV: u64 = 0xcbf2_9ce4_8422_2325;
#[allow(long_running_const_eval)]
const fn fnv(bytes: &[u8], mut h: u64) -> u64 { let mut n = 0; while n < bytes.len() { h = (h ^ bytes[n] as u64).wrapping_mul(0x100_0000_01b3); n += 1; } h }

/// Like `crate::translate`, but looks in the folder first. A file that is missing or damaged only means translating again.
pub fn translate(folder: &Path, metallib: &[u8], varyings: &[String]) -> Result<Shader> {
    let file = file(folder, metallib, varyings);
    if let Some(s) = std::fs::read(&file).ok().and_then(|b| unpack(&b)) { return Ok(s); }
    let s = crate::translate(metallib, varyings)?;
    // Under another name first, so that nobody finds half a file. Without a place on disk it still works.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let unfinished = file.with_extension(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    if std::fs::create_dir_all(folder).and_then(|_| std::fs::write(&unfinished, pack(&s))).and_then(|_| std::fs::rename(&unfinished, &file)).is_err() { let _ = std::fs::remove_file(&unfinished); }
    Ok(s)
}

fn file(folder: &Path, metallib: &[u8], varyings: &[String]) -> PathBuf {
    // Two hashes: with one of 64 bits, two shaders could meet after all.
    let hash = |start: u64| varyings.iter().fold(fnv(metallib, start ^ VERSION ^ (metallib.len() as u64) << 32), |h, v| fnv(&[0], fnv(v.as_bytes(), h)));
    folder.join(format!("{:016x}{:016x}.shader", hash(FNV), hash(0x9e37_79b9_7f4a_7c15)))
}

fn pack(s: &Shader) -> Vec<u8> {
    let mut w: Vec<u32> = vec![s.stage as u32, s.listed as u32, s.group_memory];
    let mut list = |count: usize, words: &mut dyn Iterator<Item = u32>| { w.push(count as u32); w.extend(words); };
    list(s.code.len(), &mut s.code.iter().copied());
    list(s.bindings.len(), &mut s.bindings.iter().flat_map(|b| match *b {
        Binding::Table => [0; 4],
        Binding::Texture { slot, texture: t } => [1, slot, t.dim as u32 | (t.numbers as u32) << 8, t.layers as u32 | (t.samples as u32) << 1 | (t.storage as u32) << 2],
        Binding::Sampler { slot, compare } => [2, slot, compare as u32, 0],
        Binding::Fixed { bits, compare } => [3 | (compare as u32) << 8, 0, bits as u32, (bits >> 32) as u32],
    }));
    list(s.constants.len(), &mut s.constants.iter().map(|&b| b as u32));
    list(s.locations.len(), &mut s.locations.iter().flat_map(|l| [l.0, l.1 as u32]));
    list(s.room.len(), &mut s.room.iter().flat_map(|r| [r.0, r.1]));
    list(s.varyings.len(), &mut s.varyings.iter().flat_map(|v| std::iter::once(v.len() as u32).chain(v.bytes().map(u32::from))));
    let mut b: Vec<u8> = w.into_iter().flat_map(u32::to_le_bytes).collect();
    b.extend(fnv(&b, FNV).to_le_bytes());
    b
}

fn unpack(b: &[u8]) -> Option<Shader> {
    let (b, sum) = b.split_last_chunk::<8>()?;
    if fnv(b, FNV) != u64::from_le_bytes(*sum) { return None; }
    let mut words = b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
    let mut next = || words.next();
    let numbers = |n: u32| Some(match n { 0 => Numbers::Float, 1 => Numbers::Int, 2 => Numbers::Uint, _ => return None });
    Some(Shader {
        stage: match next()? { 0 => Stage::Vertex, 1 => Stage::Fragment, 2 => Stage::Compute, _ => return None },
        listed: next()? != 0,
        group_memory: next()?,
        code: (0..next()?).map(|_| next()).collect::<Option<_>>()?,
        bindings: (0..next()?).map(|_| {
            let (kind, slot, x, y) = (next()?, next()?, next()?, next()?);
            Some(match kind & 0xff {
                0 => Binding::Table,
                1 => Binding::Texture { slot, texture: Texture { dim: match x & 0xff { 0 => Dim::Line, 1 => Dim::Flat, 2 => Dim::Solid, 3 => Dim::Cube, 4 => Dim::Buffer, _ => return None }, numbers: numbers(x >> 8)?, layers: y & 1 != 0, samples: y & 2 != 0, storage: y & 4 != 0 } },
                2 => Binding::Sampler { slot, compare: x != 0 },
                3 => Binding::Fixed { bits: x as u64 | (y as u64) << 32, compare: kind >> 8 != 0 },
                _ => return None,
            })
        }).collect::<Option<_>>()?,
        constants: (0..next()?).map(|_| u8::try_from(next()?).ok()).collect::<Option<_>>()?,
        locations: (0..next()?).map(|_| Some((next()?, numbers(next()?)?))).collect::<Option<_>>()?,
        room: (0..next()?).map(|_| Some((next()?, next()?))).collect::<Option<_>>()?,
        varyings: (0..next()?).map(|_| String::from_utf8((0..next()?).map(|_| u8::try_from(next()?).ok()).collect::<Option<_>>()?).ok()).collect::<Option<_>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_repairs() {
        let folder = std::env::temp_dir().join(format!("rwsm-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        for (bytes, varyings) in [(&include_bytes!("../tests/shaders/textures.metallib")[..], vec![]), (include_bytes!("../tests/shaders/arrays.metallib"), vec![]), (include_bytes!("../tests/shaders/group.metallib"), vec![]), (include_bytes!("../tests/shaders/placed.metallib"), vec![]), (include_bytes!("../tests/shaders/samplers.metallib"), vec!["a".to_string()])] {
            let right = crate::translate(bytes, &varyings).unwrap();
            let file = file(&folder, bytes, &varyings);
            assert_eq!(translate(&folder, bytes, &varyings).as_ref(), Ok(&right));
            let kept = std::fs::read(&file).unwrap();
            assert_eq!(unpack(&kept).as_ref(), Some(&right));
            for damaged in [&kept[..kept.len() / 2], &[&kept[..40], &[kept[40] ^ 1], &kept[41..]].concat(), &[]] {
                std::fs::write(&file, damaged).unwrap();
                assert_eq!(unpack(damaged), None);
                assert_eq!(translate(&folder, bytes, &varyings).as_ref(), Ok(&right));
                assert_eq!(std::fs::read(&file).unwrap(), kept);
            }
        }
        assert_ne!(file(&folder, b"a", &["bc".into()]), file(&folder, b"a", &["b".into(), "c".into()]));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
