//! What changes in Apple's Metal driver for virtual Macs. macOS 26 asks a GPU for `targetDeviceArchitecture`; on Intel this driver doesn't answer, and Metal
//! ends the program. One method that only says what the class above says too gives its entry to the missing one. The file on the disk stays as it is.
//! docs/rust-vm-engine-gpu.md, "The added answer", says how the places were found. A new macOS can bring a new file: RWSM finds the places in it by itself
//! (rwsm-runtime's metal.rs, which uses this file too) and writes them into the extension's spare entry.

pub const PAGE: u64 = 0x1000;
/// The name in the driver's signature, which the other versions have too.
pub const NAME: &[u8] = b"com.apple.driver.AppleParavirtGPUMetal";
/// Stands before the spare entry in the extension's file.
#[allow(dead_code)]
pub const SPARE: &[u8; 16] = b"RWSM spare entry";

/// `len` bytes at a place in the file, inside one page.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Edit { pub at: u64, pub len: u64, pub bytes: [u8; 72] }
/// One version of the driver, by the hash its signature gives for all of it.
#[repr(C)]
pub struct Version { pub hash: [u8; 20], pub edits: [Edit; 8] }

/// Places in the part for Intel; addresses and places in the file are the same up to the end of the code.
pub struct Places {
    /// Where that part starts in the file.
    pub slice: u64,
    /// The entry of supportsFunctionPointersFromRender in a method list: three distances, each from its own place, to the selector, the types and the code.
    pub entry: u64,
    /// The selector targetDeviceArchitecture; Metal's protocol for devices brings the name.
    pub selector: u64,
    /// "@16@0:8"
    pub types: u64,
    /// Unused bytes at the end of the program's code: the new method and the name of the class it needs.
    pub code: u64,
    pub class: u64,
    /// Unused bytes at the end of the driver's data, for the one object that is the answer.
    pub kept: u64,
    /// The name of the import objc_enumerationMutation, which only a programming error calls: it becomes objc_getClass. A place in the file.
    pub import: u64,
    /// What the program calls to reach these two.
    pub get_class: u64,
    pub alloc_init: u64,
}

pub const VERSIONS: &[Version] = &[
    // macOS 26.7.5 (25G450)
    version([0xc6, 0xac, 0xb7, 0x4c, 0xad, 0x37, 0xe0, 0x48, 0xd7, 0x68, 0x10, 0xa3, 0x97, 0x35, 0xce, 0xff, 0x35, 0x7e, 0x6c, 0x85],
        &Places { slice: 0x4000, entry: 0x1cd40, selector: 0x4f550, types: 0x324c8, code: 0x40330, class: 0x40380, kept: 0x52ff8, import: 0x538f3, get_class: 0x1c528, alloc_init: 0x1c510 }),
];

const fn put<const N: usize>(mut to: [u8; N], at: usize, from: u64, target: u64) -> [u8; N] {
    let d = (target.wrapping_sub(from) as u32).to_le_bytes();
    let mut i = 0;
    while i < 4 { to[at + i] = d[i]; i += 1; }
    to
}

const fn method(p: &Places) -> [u8; 12] { put(put(put([0; 12], 0, p.entry, p.selector), 4, p.entry + 4, p.types), 8, p.entry + 8, p.code) }

/// `if (!kept) { new = [[MTLTargetDeviceArchitecture alloc] init]; if (kept is still 0) kept = new; } return kept;`
const fn answer(p: &Places) -> [u8; 69] {
    let code = [
        0x55, 0x48, 0x89, 0xe5, 0x53, 0x50,              //  0 push rbp; mov rbp, rsp; push rbx; push rax
        0x48, 0x8b, 0x05, 0, 0, 0, 0,                    //  6 mov rax, [KEPT]
        0x48, 0x85, 0xc0, 0x75, 44,                      // 13 test rax, rax; jne 62
        0x48, 0x8d, 0x3d, 0, 0, 0, 0,                    // 18 lea rdi, [CLASS]
        0xe8, 0, 0, 0, 0,                                // 25 call objc_getClass
        0x48, 0x85, 0xc0, 0x74, 27,                      // 30 test rax, rax; je 62
        0x48, 0x89, 0xc7,                                // 35 mov rdi, rax
        0xe8, 0, 0, 0, 0,                                // 38 call objc_alloc_init
        0x48, 0x89, 0xc3, 0x31, 0xc0,                    // 43 mov rbx, rax; xor eax, eax
        0xf0, 0x48, 0x0f, 0xb1, 0x1d, 0, 0, 0, 0,        // 48 lock cmpxchg [KEPT], rbx
        0x48, 0x0f, 0x44, 0xc3, 0x90,                    // 57 cmove rax, rbx; nop
        0x48, 0x83, 0xc4, 0x08, 0x5b, 0x5d, 0xc3,        // 62 add rsp, 8; pop rbx; pop rbp; ret
    ];
    let code = put(put(code, 9, p.code + 13, p.kept), 21, p.code + 25, p.class);
    put(put(put(code, 26, p.code + 30, p.get_class), 39, p.code + 43, p.alloc_init), 53, p.code + 57, p.kept)
}

/// No edit; no page of any file starts there.
const NONE: Edit = Edit { at: u64::MAX, len: 0, bytes: [0; 72] };

/// Adds an edit as number `n` and, if it goes on into the next page, its rest as `n` + 1.
const fn add(mut edits: [Edit; 8], n: usize, at: u64, bytes: &[u8]) -> [Edit; 8] {
    let first = if at % PAGE + bytes.len() as u64 > PAGE { (PAGE - at % PAGE) as usize } else { bytes.len() };
    edits[n] = Edit { at, len: first as u64, bytes: [0; 72] };
    if first < bytes.len() { edits[n + 1] = Edit { at: at + first as u64, len: (bytes.len() - first) as u64, bytes: [0; 72] }; }
    let mut i = 0;
    while i < bytes.len() { if i < first { edits[n].bytes[i] = bytes[i]; } else { edits[n + 1].bytes[i - first] = bytes[i]; } i += 1; }
    edits
}

pub const fn version(hash: [u8; 20], p: &Places) -> Version {
    let edits = add(add([NONE; 8], 0, p.slice + p.entry, &method(p)), 2, p.slice + p.code, &answer(p));
    Version { hash, edits: add(add(edits, 4, p.slice + p.class, b"MTLTargetDeviceArchitecture\0"), 6, p.slice + p.import, b"_objc_getClass\0") }
}

/// A driver that answers by itself: its first page is only recognized.
#[allow(dead_code)]
pub const fn answers(hash: [u8; 20], slice: u64) -> Version { Version { hash, edits: add([NONE; 8], 0, slice, &[]) } }

/// The edits for the page of a file that starts at `offset`: their place in the page and their bytes.
pub fn edits(version: &Version, offset: u64) -> impl Iterator<Item = (usize, &[u8])> { version.edits.iter().filter(move |e| e.at & !(PAGE - 1) == offset).map(move |e| ((e.at - offset) as usize, &e.bytes[..(e.len as usize).min(72)])) }

/// Apple's own bytes under each edit, kept when the page is changed.
pub type Kept = [[u8; 72]; 8];

/// Makes the edits in the page of the file that starts at `offset` and keeps what was there.
/// # Safety
/// `page` has to be a whole page that can be written.
#[allow(dead_code)]
pub unsafe fn change(version: &Version, offset: u64, page: *mut u8, kept: *mut Kept) {
    for (n, e) in version.edits.iter().enumerate().filter(|(_, e)| e.at & !(PAGE - 1) == offset) {
        let (at, old) = (page.add((e.at - offset) as usize), kept.cast::<u8>().add(72 * n));
        copy(at, old, e.len);
        copy(e.bytes.as_ptr(), at, e.len);
    }
}

/// Puts Apple's bytes back into a copy of the `len` bytes of the file from `offset`, where the copy has the edits. Says whether it did.
/// # Safety
/// `block` has to hold `len` bytes, whole pages.
#[allow(dead_code)]
pub unsafe fn restore(version: &Version, offset: u64, block: *mut u8, len: u64, kept: *const Kept) -> bool {
    let mut any = false;
    for (n, e) in version.edits.iter().enumerate().filter(|(_, e)| e.at >= offset && e.at - offset < len) {
        let at = block.add((e.at - offset) as usize);
        if !e.bytes.iter().take(e.len as usize).enumerate().all(|(i, b)| *at.add(i) == *b) { continue; }
        copy(kept.cast::<u8>().add(72 * n), at, e.len);
        any = true;
    }
    any
}

/// Without memcpy, which an extension doesn't have.
#[allow(dead_code)]
pub unsafe fn copy(from: *const u8, to: *mut u8, len: u64) { core::arch::asm!("rep movsb", inout("rcx") len => _, inout("rsi") from => _, inout("rdi") to => _, options(nostack, preserves_flags)); }

/// Whether this version has something to do there.
pub fn wanted(version: &Version, offset: u64) -> bool { edits(version, offset).next().is_some() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_stay_inside_their_page() {
        for v in VERSIONS { for e in v.edits.iter().filter(|e| e.at != u64::MAX) { assert!(e.at % PAGE + e.len <= PAGE && wanted(v, e.at & !(PAGE - 1))); } }
        let v = &VERSIONS[0];
        assert!(!wanted(v, 0) && !wanted(v, 0x21000));
        assert_eq!(edits(v, 0x44000).map(|(at, b)| (at, b.len())).collect::<Vec<_>>(), [(0x330, 69), (0x380, 28)]);
        // One that goes on into the next page.
        let v = Version { hash: [0; 20], edits: add([NONE; 8], 0, 0x1ffe, b"abcde") };
        assert_eq!([0x1000, 0x2000].map(|page| edits(&v, page).map(|(at, b)| (at, b.to_vec())).collect::<Vec<_>>()), [vec![(0xffe, b"ab".to_vec())], vec![(0, b"cde".to_vec())]]);
        assert!(wanted(&answers([0; 20], 0x4000), 0x4000));
    }

    #[test]
    fn a_changed_block_can_be_checked() {
        // The block at 0x44000 has two edits in its first page.
        let (v, apple) = (&VERSIONS[0], (0..0x4000).map(|n| (n * 7 % 251) as u8).collect::<Vec<_>>());
        let (mut block, mut kept) = (apple.clone(), [[0; 72]; 8]);
        unsafe {
            assert!(!restore(v, 0x44000, block.as_mut_ptr(), 0x4000, &kept) && block == apple);
            change(v, 0x44000, block.as_mut_ptr(), &mut kept);
            assert!(edits(v, 0x44000).all(|(at, b)| &block[at..at + b.len()] == b) && block != apple);
            block[0x2000] ^= 1;   // damage elsewhere has to stay
            assert!(restore(v, 0x44000, block.as_mut_ptr(), 0x4000, &kept));
        }
        block[0x2000] ^= 1;
        assert!(block == apple);
    }

    #[test]
    fn distances_lead_to_their_targets() {
        let p = Places { slice: 0, entry: 0x1cd40, selector: 0x4f550, types: 0x324c8, code: 0x40330, class: 0x40380, kept: 0x52ff8, import: 0x538f3, get_class: 0x1c528, alloc_init: 0x1c510 };
        let to = |bytes: &[u8], at: usize, from: u64| from.wrapping_add_signed(i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as i64);
        assert_eq!([to(&method(&p), 0, p.entry), to(&method(&p), 4, p.entry + 4), to(&method(&p), 8, p.entry + 8)], [p.selector, p.types, p.code]);
        assert_eq!([(9, 13), (21, 25), (26, 30), (39, 43), (53, 57)].map(|(at, next)| to(&answer(&p), at, p.code + next)), [p.kept, p.class, p.get_class, p.alloc_init, p.kept]);
        // Both short jumps end at the way out.
        assert_eq!((17 + 1 + answer(&p)[17] as usize, 34 + 1 + answer(&p)[34] as usize, answer(&p)[62]), (62, 62, 0x48));
    }
}
