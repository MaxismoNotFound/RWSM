//! The extension itself, for macOS's kernel. main.rs builds it and makes a .kext of it; it isn't part of the normal build of this crate.
//!
//! When macOS loads a page of a program from the disk, the kernel compares it with the program's signature (cs_validate_page). The extension redirects the kernel's
//! calls of that function to itself, lets it do its work and then changes the few bytes of patch.rs in the pages of Apple's Metal driver for virtual Macs,
//! and of no other file. Every program that uses the driver gets these pages.
//!
//! The driver is a compressed file, which macOS checks a second time, in blocks of 16 KB, when it reads a part again (VNOP_VERIFY). Pages of the block that are still in
//! memory are checked as they are there, so a changed one would make the block fail and end the program with SIGBUS. So the extension also stands before the file system's
//! function for this check: for this file a refused block is checked once more as Apple made it.
#![no_std]
#![no_main]
mod kernel;
mod patch;
use core::arch::asm;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use kernel::Kernel;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { unsafe { asm!("ud2", options(noreturn)) } }

/// The kernel's functions, in the order of main.rs's IMPORTS: OpenCore writes their addresses here.
#[repr(C)]
pub struct Imports { log: unsafe extern "C" fn(*const c_char, ...), boot_argument: unsafe extern "C" fn(*const c_char, *mut c_void, c_int) -> c_int,
    alloc: unsafe extern "C" fn(usize) -> *mut c_void, free: unsafe extern "C" fn(*mut c_void, usize) }
extern "C" { #[link_name = "rwsm_imports"] static IMPORTS: Imports; }
core::arch::global_asm!(".section __DATA,__data", ".p2align 3", ".globl _rwsm_imports", "_rwsm_imports: .quad 0, 0, 0, 0",
    // main.rs fills it: name, version, start and stop.
    ".globl _kmod_info", "_kmod_info: .space 196",
    // RWSM fills it for a driver that isn't in VERSIONS: patch::SPARE, then a patch::Version.
    ".p2align 4", ".ascii \"RWSM spare entry\"", ".globl _rwsm_spare", "_rwsm_spare: .space {size}", size = const size_of::<patch::Version>());
extern "C" { #[link_name = "rwsm_spare"] static SPARE: patch::Version; }

unsafe fn versions() -> impl Iterator<Item = &'static patch::Version> { patch::VERSIONS.iter().chain(Some(&SPARE).filter(|v| v.hash.iter().any(|b| *b != 0))) }

macro_rules! say { ($text:literal $(, $value:expr)*) => { (IMPORTS.log)(concat!("RWSM graphics: ", $text, "\n\0").as_ptr().cast() $(, $value)*) } }

/// Tells RWSM's engine, on a port that no real device has, how it went: main.rs of rwsm-vm has the numbers. macOS's own log can't be read for that.
unsafe fn tell(what: u8) { asm!("out dx, al", in("dx") 0x5257u16, in("al") what, options(nomem, nostack, preserves_flags)); }

type Validate = unsafe extern "C" fn(vnode: *mut c_void, pager: *mut c_void, offset: u64, page: *const c_void, valid: *mut c_int, tainted: *mut c_int, no_run: *mut c_int);
/// The start of struct vnop_verify_args in XNU's sys/vnode_if.h.
#[repr(C)]
struct Check { what: *const c_void, vnode: *mut c_void, offset: u64, data: *mut u8, size: usize, block: *mut usize, state: *mut *mut c_void, flags: c_int }
type Verify = unsafe extern "C" fn(*mut Check) -> c_int;
static VALIDATE: AtomicU64 = AtomicU64::new(0);
static VERIFY: AtomicU64 = AtomicU64::new(0);
/// Where a vnode has the list of its file system's functions (0: not found), and the address of the check's number in it.
static LIST: AtomicU64 = AtomicU64::new(0);
static NUMBER: AtomicU64 = AtomicU64::new(0);
static SIGNATURE: AtomicU64 = AtomicU64::new(0);
static IDENTITY: AtomicU64 = AtomicU64::new(0);
static HASH: AtomicU64 = AtomicU64::new(0);

/// Runs `change`, which may write where the kernel only lets itself read. The processor isn't taken away from it meanwhile.
unsafe fn unlocked(change: impl FnOnce()) {
    let (flags, cr0): (u64, u64);
    asm!("pushfq", "pop {f}", "cli", "mov {c}, cr0", f = out(reg) flags, c = out(reg) cr0);
    asm!("mov cr0, {}", in(reg) cr0 & !(1 << 16));
    change();
    asm!("mov cr0, {}", in(reg) cr0);
    if flags & 0x200 != 0 { asm!("sti"); }
}

unsafe fn starts_with(text: *const u8, with: &[u8]) -> bool { with.iter().enumerate().all(|(i, b)| *text.add(i) == *b) }

/// Which version of Apple's driver a file is. None: another file. Some(None): a version that isn't known.
unsafe fn driver(vnode: *mut c_void) -> Option<Option<&'static patch::Version>> {
    let ask = |f: &AtomicU64, of: *const c_void| core::mem::transmute::<u64, unsafe extern "C" fn(*const c_void) -> *const u8>(f.load(Relaxed))(of);
    let signature = ask(&SIGNATURE, vnode);
    if signature.is_null() { return None; }
    let name = ask(&IDENTITY, signature.cast());
    if name.is_null() || !starts_with(name, patch::NAME) || *name.add(patch::NAME.len()) != 0 { return None; }
    let hash = ask(&HASH, signature.cast());
    Some(versions().find(|v| !hash.is_null() && starts_with(hash, &v.hash)))
}

/// Apple's bytes under the edits. Only one version of the driver is there, and each time the same bytes are written.
static mut KEPT: patch::Kept = [[0; 72]; 8];

unsafe extern "C" fn validate(vnode: *mut c_void, pager: *mut c_void, offset: u64, page: *const c_void, valid: *mut c_int, tainted: *mut c_int, no_run: *mut c_int) {
    let check = core::mem::transmute::<u64, Validate>(VALIDATE.load(Relaxed));
    check(vnode, pager, offset, page, valid, tainted, no_run);
    if !versions().any(|v| patch::wanted(v, offset)) { return; }
    if *valid == 0 || *tainted != 0 {
        // Reading a neighbour again makes the kernel check a changed page once more. The kernel holds locks here that forbid asking for memory, so there is one page for this.
        static BUSY: AtomicBool = AtomicBool::new(false);
        #[link_section = "__DATA,__data"]   // main.rs gives an extension no memory that isn't in its file
        static mut COPY: [u8; patch::PAGE as usize] = [0; patch::PAGE as usize];
        let Some(Some(version)) = driver(vnode) else { return };
        while BUSY.swap(true, Acquire) { core::hint::spin_loop(); }
        let copy = (&raw mut COPY).cast::<u8>();
        patch::copy(page.cast(), copy, patch::PAGE);
        if patch::restore(version, offset, copy, patch::PAGE, &raw const KEPT) { check(vnode, pager, offset, copy.cast(), valid, tainted, no_run); }
        BUSY.store(false, Release);
        return;
    }
    static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    match driver(vnode) {
        Some(Some(version)) => {
            stand_before(vnode);
            unlocked(|| patch::change(version, offset, page.cast_mut().cast(), &raw mut KEPT));
            if !SAID[0].swap(true, Relaxed) { tell(1); say!("Apple's driver now answers targetDeviceArchitecture"); }
        }
        Some(None) => if !SAID[1].swap(true, Relaxed) { tell(2); say!("Apple's driver is another version than RWSM knows; nothing changed"); }
        None => {}
    }
}

/// Puts `verify` into the list of functions of this file's file system.
unsafe fn stand_before(vnode: *mut c_void) {
    let list = LIST.load(Relaxed);
    if list == 0 { return; }
    let functions = *vnode.byte_add(list as usize).cast::<*mut u64>();
    let (place, ours) = (functions.offset(*(NUMBER.load(Relaxed) as *const c_int) as isize), verify as *const () as u64);
    let old = place.read_volatile();
    if old == ours { return; }
    VERIFY.store(old, Relaxed);
    unlocked(|| place.write_volatile(ours));
}

unsafe extern "C" fn verify(c: *mut Check) -> c_int {
    let check = core::mem::transmute::<u64, Verify>(VERIFY.load(Relaxed));
    let refused = check(c);
    let (data, size) = ((*c).data, (*c).size);
    if refused == 0 || data.is_null() || size == 0 || !(*c).state.is_null() || (*c).flags != 0 { return refused; }
    let Some(Some(version)) = driver((*c).vnode) else { return refused };
    // The pages themselves stay as they are: programs are using them.
    let copy = (IMPORTS.alloc)(size).cast::<u8>();
    if copy.is_null() { return refused; }
    patch::copy(data, copy, size as u64);
    let mut result = refused;
    if patch::restore(version, (*c).offset, copy, size as u64, &raw const KEPT) {
        (*c).data = copy;
        result = check(c);
        (*c).data = data;
    }
    (IMPORTS.free)(copy.cast(), size);
    result
}

unsafe fn redirect() -> Option<()> {
    let known = IMPORTS.log as *const () as u64;
    // Without it the kernel gives the memory with its symbols back.
    let mut keep = 0u32;
    if (IMPORTS.boot_argument)(c"keepsyms".as_ptr(), (&raw mut keep).cast(), 4) == 0 || keep == 0 { say!("the boot argument keepsyms=1 is missing"); return None; }
    let kernel = Kernel::find(known, b"_IOLog\0")?;
    for (to, name) in [(&VALIDATE, &b"_cs_validate_page\0"[..]), (&SIGNATURE, b"_ubc_get_cs_blobs\0"), (&IDENTITY, b"_csblob_get_identity\0"), (&HASH, b"_csblob_get_cdhash\0")] { to.store(kernel.symbol(name)?, Relaxed); }
    let mut calls = [0u64; 8];
    let count = kernel.calls(VALIDATE.load(Relaxed), &mut calls);
    let calls = calls.get(..count).filter(|c| !c.is_empty())?;
    let ours = validate as *const () as u64;
    if calls.iter().any(|at| kernel::distance(*at, ours).is_none()) { return None; }
    // Before the first page is changed. The driver works without it too, until macOS's memory is nearly full.
    let check = kernel.symbol(b"_VNOP_VERIFY\0").zip(kernel.symbol(b"_vnop_verify_desc\0"));
    match check.and_then(|(function, number)| Some((kernel::list(function, number)?, number))) {
        Some((list, number)) => { NUMBER.store(number, Relaxed); LIST.store(list, Relaxed); }
        None => say!("the check of compressed files isn't as expected; Metal programs can crash when memory is short"),
    }
    // In one write each: another processor may be on its way to the call.
    for at in calls { let to = kernel::distance(*at, ours)?; unlocked(|| asm!("mov dword ptr [{}], {:e}", in(reg) at + 1, in(reg) to)); }
    say!("ready, %d calls", count as c_int);
    Some(())
}

/// Always succeeds: macOS has to start with or without it.
#[no_mangle]
unsafe extern "C" fn rwsm_start(_: *mut c_void, _: *mut c_void) -> c_int {
    if redirect().is_none() { tell(3); say!("this kernel isn't as expected; nothing changed"); }
    0
}

/// The kernel calls into the extension, so it can't go.
#[no_mangle]
unsafe extern "C" fn rwsm_stop(_: *mut c_void, _: *mut c_void) -> c_int { 5 }
