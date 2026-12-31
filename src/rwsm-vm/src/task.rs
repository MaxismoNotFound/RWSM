//! The memory of the Mac's programs as the GPU sees it. Each program with a GPU has a task with its own page table and its own list of objects. The graphics commands name addresses and objects in them.
//! Everything here comes from macOS and can be wrong: what doesn't fit is None. How it was found is in docs/rust-vm-engine-gpu.md.
use crate::mem::Ram;
use rwsm_gpu::state::{words, Object};

const PAGE: u64 = 4096;
/// Each level of a page table resolves this many bits of the address: 1024 entries of 4 bytes, each a page number or 0.
const BITS: u32 = 10;
/// In the last level: the GPU may write to this page. Files mapped by a program come without it.
const WRITABLE: u32 = 1 << 31;
/// An entry in the list of objects: the kind and length of its description in 4 bytes, and the description's address in 8.
const ENTRY: u64 = 12;

/// `page` describes the task's table: it starts with the table's first page and the number of levels. `heap` is where the objects are: first the list, then their descriptions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Task { pub page: u32, pub heap: u64, pub heap_size: u32 }

impl Task {
    /// Where this address of the task is in the Mac's memory. None: nothing is mapped there, or it is only for reading and `write` is set.
    fn find(&self, ram: &Ram, address: u64, write: bool) -> Option<u64> {
        // Outside the memory `u32` gives 0, which is also "nothing here".
        let word = |page: u32, i: u64| ram.u32(((page as u64) << 12) + i * 4);
        let levels = word(self.page, 1);
        if !(1..=3).contains(&levels) || address >> (12 + BITS * levels) != 0 { return None; }
        let mut entry = word(self.page, 0);
        for level in (0..levels).rev() {
            if entry == 0 { return None; }
            entry = word(entry, address >> (12 + BITS * level) & ((1 << BITS) - 1));
        }
        (entry != 0 && (!write || entry & WRITABLE != 0)).then_some(((entry & !WRITABLE) as u64) << 12 | address % PAGE)
    }

    /// The parts of the Mac's memory that hold this range, in order: address, length. Neighbours are one part. None: some of it isn't mapped, or with `write` some of it is only for reading.
    pub fn parts(&self, ram: &Ram, address: u64, len: u64, write: bool) -> Option<Vec<(u64, u64)>> {
        // A table can map the same page again and again, so without a limit a small one could ask for any amount.
        if len > ram.low() + ram.high() { return None; }
        let (mut at, end, mut parts) = (address, address.checked_add(len)?, Vec::<(u64, u64)>::new());
        while at < end {
            let (found, n) = (self.find(ram, at, write)?, (PAGE - at % PAGE).min(end - at));
            ram.at(found, n)?;
            match parts.last_mut() { Some(p) if p.0 + p.1 == found && ram.at(p.0, p.1 + n).is_some() => p.1 += n, _ => parts.push((found, n)) }
            at += n;
        }
        Some(parts)
    }

    /// A copy of this range.
    pub fn read(&self, ram: &Ram, address: u64, len: u64) -> Option<Vec<u8>> {
        // The length can be nonsense.
        if len > ram.low() + ram.high() { return None; }
        let mut bytes = vec![0; len as usize];
        self.copy(ram, address, &mut bytes).then_some(bytes)
    }
    /// The same into memory that is there. False: some of it isn't mapped.
    pub fn copy(&self, ram: &Ram, address: u64, to: &mut [u8]) -> bool {
        let Some(parts) = self.parts(ram, address, to.len() as u64, false) else { return false };
        let mut rest = to;
        parts.into_iter().all(|(at, n)| { let (now, later) = std::mem::take(&mut rest).split_at_mut(n as usize); rest = later; ram.read(at, now) })
    }

    /// Writes all of it or, where the GPU may not write, nothing. False: nothing.
    pub fn write(&self, ram: &Ram, address: u64, bytes: &[u8]) -> bool {
        let Some(parts) = self.parts(ram, address, bytes.len() as u64, true) else { return false };
        let mut rest = bytes;
        parts.into_iter().all(|(at, n)| { let (now, later) = rest.split_at(n as usize); rest = later; ram.write(at, now) })
    }

    /// The highest number an object can have, and one more. The list takes 3/64 of the heap.
    pub fn objects(&self) -> u32 { self.heap_size / 256 }

    /// The whole list: each object's kind with the length of its description, and where that is. 0: none.
    pub fn list(&self, ram: &Ram) -> Vec<(u32, u64)> { let all: Vec<u32> = words(&self.read(ram, self.heap, self.objects() as u64 * ENTRY).unwrap_or_default()).collect(); all.chunks_exact(3).map(|w| (w[0], w[1] as u64 | (w[2] as u64) << 32)).collect() }

    /// The object with this number. None: there is none.
    pub fn object(&self, ram: &Ram, number: u32) -> Option<Object> {
        if number >= self.objects() { return None; }
        let entry = self.read(ram, self.heap.checked_add(number as u64 * ENTRY)?, ENTRY)?;
        let mut w = words(&entry);
        let (what, low, high) = (w.next()?, w.next()?, w.next()?);
        if what == 0 { return None; }
        Some(Object { kind: what as u8, about: self.read(ram, low as u64 | (high as u64) << 32, (what >> 8) as u64)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(ram: &Ram, page: u64, i: u64, value: u32) { assert!(ram.write(page * PAGE + i * 4, &value.to_le_bytes())); }

    /// A task as the driver makes them, with its heap at 0x1000 and a buffer of 3 pages at 0x101000 that lie apart in the memory.
    fn task() -> (Ram, Task) {
        let ram = Ram::new(64 * PAGE);
        for (i, w) in [(0, 2), (1, 3), (6, 4)] { put(&ram, 1, i, w); }
        put(&ram, 2, 0, 3); put(&ram, 3, 0, 4);   // the upper levels
        for (at, page) in [(1, 10 | WRITABLE), (0xd, 11 | WRITABLE), (0x101, 20 | WRITABLE), (0x102, 21), (0x103, 30 | WRITABLE), (0x104, 64 | WRITABLE)] { put(&ram, 4, at, page); }
        for (i, w) in [0x1001, 0xd000, 0].into_iter().enumerate() { put(&ram, 10, 3 + i as u64, w); }
        for (i, w) in [0x3000, 0, 0x101, 0].into_iter().enumerate() { put(&ram, 11, i as u64, w); }
        for (page, value) in [(20, 1), (21, 2), (30, 3)] { put(&ram, page, 0, value); put(&ram, page, 1023, value + 10); }
        (ram, Task { page: 1, heap: 0x1000, heap_size: 0x100000 })
    }

    #[test]
    fn finds_a_buffer_through_its_object() {
        let (ram, task) = task();
        let b = task.object(&ram, 1).unwrap().buffer().unwrap();
        let (address, len) = (b.at, b.len);
        assert_eq!((address, len), (0x101000, 0x3000));
        assert_eq!(task.parts(&ram, address, len, false), Some(vec![(20 * PAGE, 2 * PAGE), (30 * PAGE, PAGE)]));   // also the page that is only for reading
        let b: Vec<u32> = words(&task.read(&ram, address, len).unwrap()).collect();
        assert_eq!([b[0], b[1023], b[1024], b[2047], b[2048], b[3071]], [1, 11, 2, 12, 3, 13]);
        assert_eq!(words(&task.read(&ram, address + 0x1ffc, 8).unwrap()).collect::<Vec<_>>(), [12, 3]);   // over a page's end
        assert_eq!([0, 2, 0xfff, 0x1000, u32::MAX].map(|n| task.object(&ram, n)), [const { None }; 5]);
    }

    #[test]
    fn writes_only_where_the_gpu_may() {
        let (ram, task) = task();
        put(&ram, 4, 0x103, 31 | WRITABLE); put(&ram, 4, 0x102, 21 | WRITABLE);
        assert!(task.write(&ram, 0x101ffe, &[1, 2, 3, 4]));   // over a page's end
        assert_eq!(task.read(&ram, 0x101ffe, 4), Some(vec![1, 2, 3, 4]));
        put(&ram, 4, 0x102, 21);
        assert!(!task.write(&ram, 0x101ffe, &[9; 4]) && !task.write(&ram, 0x200000, &[9]));
        assert_eq!(task.read(&ram, 0x101ffe, 4), Some(vec![1, 2, 3, 4]));   // not even the part that could be written
    }

    #[test]
    fn refuses_what_leads_nowhere() {
        let (ram, task) = task();
        for (address, len) in [(0x100000, 1), (0x103000, 0x1001), (0x104000, 1), (1 << 42, 1), (u64::MAX, 2), (0x101000, u64::MAX), (0x400000, 1)] { assert_eq!(task.parts(&ram, address, len, false), None, "{address:#x}+{len:#x}"); }
        put(&ram, 10, 4, 0x103ff8);   // a description that reaches past what is mapped into nothing
        assert_eq!(task.object(&ram, 1), None);
        put(&ram, 3, 0, u32::MAX);   // a table outside the memory
        assert_eq!(task.read(&ram, 0x101000, 1), None);
        for levels in [0, 4, u32::MAX] { put(&ram, 1, 1, levels); assert_eq!(task.read(&ram, 0x101000, 1), None); }
        assert_eq!(Task { page: u32::MAX, ..task }.read(&ram, 0, 1), None);
    }
}
