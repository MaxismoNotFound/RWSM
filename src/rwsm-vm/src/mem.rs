//! The Mac's memory: one block of this process, mapped into the VM below and above the 4 GB hole.
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::{Memory::*, Threading::GetCurrentProcess};

/// Where the part of the memory that doesn't fit below starts.
pub const HIGH: u64 = 4 << 30;
/// The most memory below 4 GB. The PCI devices' window follows it.
pub const LOW: u64 = 2 << 30;

/// `section`: what the block is a view of, so that single pages can be seen in a second place.
pub struct Ram { base: *mut u8, size: u64, low: u64, section: HANDLE }
unsafe impl Send for Ram {}
unsafe impl Sync for Ram {}

/// Pages of the Mac's memory that lie apart, side by side: for the graphics card, which works right in them.
pub struct Window { pub base: *mut u8, pub len: u64, parts: Vec<u64>, seen: usize }
unsafe impl Send for Window {}
unsafe impl Sync for Window {}

/// Zeroed, page-aligned memory.
pub fn pages(size: usize) -> *mut u8 {
    let p = unsafe { VirtualAlloc(null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    assert!(!p.is_null(), "Windows has no {} MB of memory left", size >> 20);
    p.cast()
}

impl Ram {
    /// Zeroed.
    pub fn new(size: u64) -> Ram {
        let (section, base) = unsafe { let s = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, (size >> 32) as u32, size as u32, null()); (s, if s.is_null() { null_mut() } else { MapViewOfFile(s, FILE_MAP_ALL_ACCESS, 0, 0, 0).Value.cast::<u8>() }) };
        assert!(!base.is_null(), "Windows has no {} MB of memory left", size >> 20);
        Ram { base, size, low: size.min(LOW), section }
    }

    /// The parts, address and length in whole pages, side by side. None: they aren't memory, or Windows can't. The window can outlive the `Ram`.
    pub fn window(&self, parts: &[(u64, u64)]) -> Option<Window> {
        let len = parts.iter().map(|p| p.1).sum::<u64>();
        if len == 0 || parts.iter().any(|p| p.0 % 4096 != 0 || p.1 == 0 || p.1 % 4096 != 0) { return None; }
        let offsets: Vec<u64> = parts.iter().map(|p| self.at(p.0, p.1).map(|a| a as u64 - self.base as u64)).collect::<Option<_>>()?;
        unsafe {
            let me = GetCurrentProcess();
            let base = VirtualAlloc2(me, null(), len as usize, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, null_mut(), 0).cast::<u8>();
            if base.is_null() { return None; }
            let mut w = Window { base, len, parts: parts.iter().map(|p| p.1).collect(), seen: 0 };
            let mut at = 0;
            for (n, (offset, len)) in offsets.into_iter().zip(parts.iter().map(|p| p.1)).enumerate() {
                let here = base.add(at as usize).cast();
                // Each part first gets a place of its own.
                let split = n + 1 == parts.len() || VirtualFree(here, len as usize, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0;
                if !split || MapViewOfFile3(self.section, me, here, offset, len as usize, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, null_mut(), 0).Value.is_null() {
                    // The rest is one place, or this part's and one more.
                    VirtualFree(here, 0, MEM_RELEASE);
                    if split && n + 1 < parts.len() { VirtualFree(base.add((at + len) as usize).cast(), 0, MEM_RELEASE); }
                    return None;
                }
                w.seen = n + 1;
                at += len;
            }
            Some(w)
        }
    }

    pub fn low(&self) -> u64 { self.low }
    pub fn high(&self) -> u64 { self.size - self.low }

    /// The blocks to map: guest address, host address, size.
    pub fn blocks(&self) -> Vec<(u64, *mut u8, u64)> {
        let mut blocks = vec![(0, self.base, self.low)];
        if self.high() > 0 { blocks.push((HIGH, unsafe { self.base.add(self.low as usize) }, self.high())); }
        blocks
    }

    /// Host address of this whole range. None: a part isn't memory.
    pub fn at(&self, address: u64, len: u64) -> Option<*mut u8> {
        let end = address.checked_add(len)?;
        let offset = if end <= self.low { address } else if address >= HIGH && end - HIGH <= self.high() { address - HIGH + self.low } else { return None };
        Some(unsafe { self.base.add(offset as usize) })
    }

    /// What the guest reads and writes at the same time is its own business: each access is one of plain bytes.
    pub fn read(&self, address: u64, to: &mut [u8]) -> bool {
        self.at(address, to.len() as u64).map(|p| unsafe { std::ptr::copy_nonoverlapping(p, to.as_mut_ptr(), to.len()) }).is_some()
    }
    pub fn write(&self, address: u64, from: &[u8]) -> bool {
        self.at(address, from.len() as u64).map(|p| unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), p, from.len()) }).is_some()
    }
    pub fn bytes<const N: usize>(&self, address: u64) -> [u8; N] { let mut b = [0; N]; self.read(address, &mut b); b }
    pub fn u32(&self, address: u64) -> u32 { u32::from_le_bytes(self.bytes(address)) }
    pub fn u64(&self, address: u64) -> u64 { u64::from_le_bytes(self.bytes(address)) }
}

impl Drop for Ram { fn drop(&mut self) { unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.cast() }); CloseHandle(self.section); } } }
impl Drop for Window { fn drop(&mut self) { let mut at = 0; for len in &self.parts[..self.seen] { unsafe { UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.add(at as usize).cast() }, 0); } at += len; } } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_pages_side_by_side() {
        let ram = Ram::new(LOW + 0x10000);
        for (page, value) in [(3, 1u8), (4, 2), (9, 3)] { ram.write(page * 4096, &[value; 4096]); }
        ram.write(HIGH + 4096, &[4; 4096]);
        let w = ram.window(&[(HIGH + 4096, 4096), (3 * 4096, 8192), (9 * 4096, 4096)]).unwrap();
        let bytes = unsafe { std::slice::from_raw_parts_mut(w.base, w.len as usize) };
        assert_eq!([0, 4096, 8192, 12288, 16383].map(|i| bytes[i]), [4, 1, 2, 3, 3]);
        bytes[4096] = 9; ram.write(9 * 4096, &[8]);
        assert_eq!((ram.bytes(3 * 4096), bytes[12288]), ([9], 8));   // it is the same memory
        for wrong in [&[][..], &[(0, 0)], &[(1, 4096)], &[(0, 100)], &[(LOW, 4096)], &[(0, 4096), (LOW + 0x100000, 4096)]] { assert!(ram.window(wrong).is_none()); }
        drop(ram);
        assert_eq!(bytes[4096], 9);
    }

    #[test]
    fn leaves_the_hole_below_4_gb() {
        let ram = Ram::new(LOW + 0x10000);
        assert!(ram.write(LOW - 4, &[1; 4]) && ram.write(HIGH, &[2; 4]));
        assert!(ram.at(LOW - 2, 4).is_none() && ram.at(LOW, 1).is_none() && ram.at(HIGH - 1, 2).is_none());
        assert!(ram.at(HIGH + 0xffff, 1).is_some() && ram.at(HIGH + 0xffff, 2).is_none() && ram.at(u64::MAX, 2).is_none());
        assert_eq!((ram.u32(LOW - 4), ram.u32(HIGH)), (0x01010101, 0x02020202));
    }
}
