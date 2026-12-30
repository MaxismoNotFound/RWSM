//! Apple's container for compiled shaders, `metallib`: a list of functions, then their bitcode. macOS sends one function in each.
use crate::{fail, Result};

#[derive(Debug, PartialEq)]
pub struct Function<'a> { pub name: String, pub bitcode: &'a [u8] }

fn long(b: &[u8], at: usize) -> Option<usize> { usize::try_from(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?)).ok() }
fn word(b: &[u8], at: usize) -> Option<usize> { Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize) }

/// The header has the file's length at 0x10, then where the list of functions starts, its length, and the same for two kinds of notes and the bitcode.
pub fn functions(b: &[u8]) -> Result<Vec<Function<'_>>> {
    if !b.starts_with(b"MTLB") { fail!("not a metallib: it starts with {:02x?}", &b[..b.len().min(4)]); }
    read(b).ok_or_else(|| "a metallib that isn't whole".into())
}

fn read(b: &[u8]) -> Option<Vec<Function<'_>>> {
    let (list, code) = (long(b, 0x18)?, b.get(long(b, 0x48)?..)?);
    let mut at = list.checked_add(4)?;
    // Each entry: its length, then tags with 4 letters, a length of 2 bytes and the content.
    (0..word(b, list)?).map(|_| {
        let end = at.checked_add(word(b, at)?)?;
        let entry = b.get(at + 4..end)?;
        at = end;
        let (mut name, mut start, mut len, mut rest) = (None, None, None, entry);
        while let Some((tag, r)) = rest.split_at_checked(4).filter(|t| t.0 != b"ENDT") {
            let (n, r) = r.split_at_checked(2)?;
            let (content, r) = r.split_at_checked(u16::from_le_bytes([n[0], n[1]]) as usize)?;
            match tag { b"NAME" => name = Some(String::from_utf8_lossy(content).trim_end_matches('\0').to_string()), b"OFFT" => start = long(content, 16), b"MDSZ" => len = long(content, 0), _ => {} }
            rest = r;
        }
        let bitcode = code.get(start?..)?.get(..len?)?;
        Some(Function { name: name?, bitcode })
    }).collect()
}
