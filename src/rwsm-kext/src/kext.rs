//! The extension itself, for macOS's kernel. main.rs builds it and makes a .kext of it; it isn't part of the normal build of this crate.
//!
//! When macOS loads a page of a program from the disk, the kernel compares it with the program's signature (cs_validate_page). The extension redirects the kernel's
//! calls of that function to itself, lets it do its work and then changes the few bytes of patch.rs in the pages of Apple's Metal driver for virtual Macs,
//! and of no other file. Every program that uses the driver gets these pages.
#![no_std]
#![no_main]
mod kernel;
mod patch;
use core::arch::asm;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use kernel::Kernel;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { unsafe { asm!("ud2", options(noreturn)) } }

/// The kernel's functions, in the order of main.rs's IMPORTS: OpenCore writes their addresses here.
#[repr(C)]
pub struct Imports { log: unsafe extern "C" fn(*const c_char, ...), boot_argument: unsafe extern "C" fn(*const c_char, *mut c_void, c_int) -> c_int }
extern "C" { #[link_name = "rwsm_imports"] static IMPORTS: Imports; }
core::arch::global_asm!(".section __DATA,__data", ".p2align 3", ".globl _rwsm_imports", "_rwsm_imports: .quad 0, 0",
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
static VALIDATE: AtomicU64 = AtomicU64::new(0);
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

unsafe extern "C" fn validate(vnode: *mut c_void, pager: *mut c_void, offset: u64, page: *const c_void, valid: *mut c_int, tainted: *mut c_int, no_run: *mut c_int) {
    let ask = |f: &AtomicU64, of: *const c_void| core::mem::transmute::<u64, unsafe extern "C" fn(*const c_void) -> *const u8>(f.load(Relaxed))(of);
    core::mem::transmute::<u64, Validate>(VALIDATE.load(Relaxed))(vnode, pager, offset, page, valid, tainted, no_run);
    if !versions().any(|v| patch::wanted(v, offset)) || *valid == 0 || *tainted != 0 { return; }
    let signature = ask(&SIGNATURE, vnode);
    if signature.is_null() { return; }
    let name = ask(&IDENTITY, signature.cast());
    if name.is_null() || !starts_with(name, patch::NAME) || *name.add(patch::NAME.len()) != 0 { return; }
    let hash = ask(&HASH, signature.cast());
    static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    match versions().find(|v| !hash.is_null() && starts_with(hash, &v.hash)) {
        Some(version) => {
            for (at, bytes) in patch::edits(version, offset) { 
                // Without memcpy, which an extension doesn't have.
                unlocked(|| asm!("rep movsb", inout("rcx") bytes.len() => _, inout("rsi") bytes.as_ptr() => _, inout("rdi") page.cast::<u8>().add(at) => _));
            }
            if !SAID[0].swap(true, Relaxed) { tell(1); say!("Apple's driver now answers targetDeviceArchitecture"); }
        }
        None => if !SAID[1].swap(true, Relaxed) { tell(2); say!("Apple's driver is another version than RWSM knows; nothing changed"); }
    }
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
