//! Finds a function of macOS's kernel by its name, and the calls to it, in the running kernel's own tables. Used for functions the kernel doesn't offer to extensions.
//! Nothing here allocates or can panic: a table that isn't as expected gives None.

/// The kernel in memory. Addresses are the ones it runs at.
pub struct Kernel { code: (u64, u64), names: (u64, u64), symbols: (u64, u64), shift: u64 }

unsafe fn u32_at(at: u64) -> u32 { (at as *const u32).read_unaligned() }
unsafe fn u64_at(at: u64) -> u64 { (at as *const u64).read_unaligned() }
unsafe fn same(at: u64, end: u64, text: &[u8]) -> bool { at < end && text.len() as u64 <= end - at && text.iter().enumerate().all(|(i, b)| *((at + i as u64) as *const u8) == *b) }

impl Kernel {
    /// `known` is the address of the function `name` (with its underscore and a zero at the end).
    /// # Safety
    /// `known` has to be in the kernel's first segment, and the kernel's symbols still in memory (boot argument keepsyms).
    pub unsafe fn find(known: u64, name: &[u8]) -> Option<Kernel> {
        // The segment starts with the program's header; all pages before the function belong to it.
        let mut header = known & !0xfff;
        while u32_at(header) != 0xfeed_facf || u32_at(header + 12) != 2 { header = header.checked_sub(0x1000).filter(|h| known - h < 64 << 20)?; }
        let (mut at, end) = (header + 32, header + 32 + u32_at(header + 20) as u64);
        let (mut text, mut code, mut tables, mut symtab) = (None, None, None, None);
        while at + 8 <= end {
            let size = u32_at(at + 4) as u64;
            if size < 8 || size > end - at { return None; }
            match u32_at(at) {
                0x19 if same(at + 8, end, b"__TEXT\0") => {
                    text = Some(u64_at(at + 24));
                    let sections = u32_at(at + 64) as u64;
                    if sections > (size - 72) / 80 { return None; }
                    code = (0..sections).map(|n| at + 72 + 80 * n).find(|s| same(*s, end, b"__text\0")).map(|s| (u64_at(s + 32), u64_at(s + 40)));
                }
                0x19 if same(at + 8, end, b"__LINKEDIT\0") => tables = Some((u64_at(at + 24), u64_at(at + 40), u64_at(at + 48))),
                0x2 => symtab = Some([8, 12, 16, 20].map(|n| u32_at(at + n) as u64)),
                _ => {}
            }
            at += size;
        }
        let (text, code, (tables, place, length), [symbols, count, names, names_size]) = (text?, code?, tables?, symtab?);
        // These tables say where the kernel was meant to be, or where it is: both work.
        let moved = header.wrapping_sub(text);
        let inside = |from: u64, size: u64| from.checked_sub(place).filter(|o| *o <= length && size <= length - *o).map(|o| tables.wrapping_add(moved) + o);
        let (symbols, names) = (inside(symbols, count * 16)?, inside(names, names_size)?);
        let mut kernel = Kernel { code: (code.0.wrapping_add(moved), code.1), names: (names, names + names_size), symbols: (symbols, count), shift: 0 };
        kernel.shift = known.wrapping_sub(kernel.symbol(name)?);
        Some(kernel)
    }

    /// # Safety
    /// As for `find`.
    pub unsafe fn symbol(&self, name: &[u8]) -> Option<u64> {
        let at = (0..self.symbols.1).map(|n| self.symbols.0 + 16 * n).find(|s| *((s + 4) as *const u8) & 0xee == 0x0e && same(self.names.0 + u32_at(*s) as u64, self.names.1, name))?;
        Some(u64_at(at + 8).wrapping_add(self.shift))
    }

    /// Puts the calls (0xe8 and a distance of four bytes) to `target` into `calls`. Gives how many there are.
    /// # Safety
    /// As for `find`.
    pub unsafe fn calls(&self, target: u64, calls: &mut [u64]) -> usize {
        let mut found = 0;
        for at in self.code.0..self.code.0 + self.code.1.saturating_sub(4) {
            if *(at as *const u8) != 0xe8 || (at + 5).wrapping_add_signed(u32_at(at + 1) as i32 as i64) != target { continue; }
            if let Some(to) = calls.get_mut(found) { *to = at; }
            found += 1;
        }
        found
    }
}

/// Where a vnode has the list of its file system's functions: `function` (a VNOP_ one) loads it, and right after it the number at `number`, its own place in that list.
/// # Safety
/// `function` has to be a function of the kernel.
pub unsafe fn list(function: u64, number: u64) -> Option<u64> {
    let b = |at: u64| *(at as *const u8);
    // mov r64, [r64 + distance]; movsxd r64, [rip + distance]
    let at = (function..function + 200).find(|at| b(*at) & 0xfa == 0x48 && b(at + 1) == 0x8b && b(at + 2) & 0xc0 == 0x80 && b(at + 2) & 7 != 4
        && b(at + 7) & 0xfb == 0x48 && b(at + 8) == 0x63 && b(at + 9) & 0xc7 == 5 && (at + 14).wrapping_add_signed(u32_at(at + 10) as i32 as i64) == number)?;
    Some(u32_at(at + 3) as u64)
}

/// The distance for a call at `at` to `target`.
pub fn distance(at: u64, target: u64) -> Option<i32> { i32::try_from(target.wrapping_sub(at + 5) as i64).ok() }

#[cfg(test)]
mod tests {
    use super::*;

    /// A small kernel: header, two segments, a call to `_hidden`, and the tables. `meant` is where its tables say it is.
    fn kernel(meant: u64) -> (Vec<u8>, u64) {
        let mut memory = vec![0u8; 0x5000];
        let base = (memory.as_ptr() as u64 + 0xfff) & !0xfff;
        let o = (base - memory.as_ptr() as u64) as usize;
        let mut put = |at: usize, bytes: &[u8]| memory[o + at..o + at + bytes.len()].copy_from_slice(bytes);
        let words = |w: &[u64]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let halves = |w: &[u32]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        put(0, &halves(&[0xfeed_facf, 0x0100_0007, 3, 2, 3, 152 + 72 + 24]));
        put(32, &halves(&[0x19, 152])); put(40, b"__TEXT"); put(56, &words(&[meant, 0x2000, 0, 0x2000])); put(96, &halves(&[1]));
        put(104, b"__text"); put(136, &words(&[meant + 0x1000, 0x100]));
        put(184, &halves(&[0x19, 72])); put(192, b"__LINKEDIT"); put(208, &words(&[meant + 0x2000, 0x1000, 0x8000, 0x1000]));
        put(256, &halves(&[2, 24, 0x8000, 2, 0x8100, 20]));
        // A call at 0x1010 to _hidden at 0x1080, and one to elsewhere.
        put(0x1010, &[0xe8]); put(0x1011, &0x6bi32.to_le_bytes()); put(0x1020, &[0xe8, 1, 0, 0, 0]);
        put(0x2000, &halves(&[1])); put(0x2004, &[0x0f]); put(0x2008, &words(&[meant + 0x1000]));
        put(0x2010, &halves(&[8])); put(0x2014, &[0x0f]); put(0x2018, &words(&[meant + 0x1080]));
        put(0x2100, b"\0_known\0_hidden\0");
        (memory, base)
    }

    #[test]
    fn finds_functions_and_calls() {
        for meant in [None, Some(0xffff_ff80_0020_0000)] {
            // The tables can name the place where it is, or the one where it was meant to be.
            let (mut memory, mut base) = kernel(meant.unwrap_or(0));
            if meant.is_none() { let again = kernel(base); if again.1 == base { (memory, base) = again; } else { (memory, base) = kernel(again.1); } }
            unsafe {
                let k = Kernel::find(base + 0x1000, b"_known\0").unwrap();
                let hidden = k.symbol(b"_hidden\0").unwrap();
                assert_eq!((hidden, k.symbol(b"_hid\0"), k.symbol(b"_hidden\0more than there is")), (base + 0x1080, None, None));
                let mut calls = [0; 2];
                assert_eq!((k.calls(hidden, &mut calls), calls), (1, [base + 0x1010, 0]));
                assert!(Kernel::find(base + 0x1000, b"_other\0").is_none());
            }
            drop(memory);
        }
    }

    #[test]
    fn finds_the_list_of_functions() {
        // From macOS 26.7.5's VNOP_VERIFY: mov rcx, [r15 + 0xd0]; movsxd rdx, [rip + 0x9d2f8a]
        let mut code = vec![0x90u8; 300];
        code[112..126].copy_from_slice(&[0x49, 0x8b, 0x8f, 0xd0, 0, 0, 0, 0x48, 0x63, 0x15, 0x8a, 0x2f, 0x9d, 0]);
        let function = code.as_ptr() as u64;
        assert_eq!(unsafe { [list(function, function + 126 + 0x9d2f8a), list(function, function)] }, [Some(0xd0), None]);
    }

    #[test]
    fn refuses_tables_outside_their_segment() {
        let (mut memory, base) = kernel(0x10_0000);
        let o = (base - memory.as_ptr() as u64) as usize;
        memory[o + 256 + 12..o + 256 + 16].copy_from_slice(&5000u32.to_le_bytes());   // more symbols than fit
        assert!(unsafe { Kernel::find(base + 0x1000, b"_known\0") }.is_none());
        assert_eq!((distance(0x1010, 0x1080), distance(0, 1 << 40)), (Some(0x6b), None));
    }
}
