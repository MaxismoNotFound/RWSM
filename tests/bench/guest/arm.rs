//! work.rs without an operating system, for QEMU's "virt" board and the prototype.
#![no_std]
#![no_main]
use core::arch::{asm, global_asm};
use core::fmt::Write;
#[path = "work.rs"] mod work;

// Memory as normal memory, 1 GiB at a time, so that unaligned accesses work; then the stack and the program.
global_asm!(r#"
.section .text.start, "ax"
.global _start
_start:
    adrp x0, table
    mov x1, #0x401              // 0 to 1 GiB: devices
    str x1, [x0]
    mov x1, #0x705              // 1 to 2 GiB: memory
    movk x1, #0x4000, lsl #16
    str x1, [x0, #8]
    msr ttbr0_el1, x0
    mov x1, #0xff00             // kind 0: device, kind 1: normal
    msr mair_el1, x1
    ldr x1, =0x200803519        // 39-bit addresses, 4 KiB pages, cached, shared
    msr tcr_el1, x1
    mov x1, #0x300000
    msr cpacr_el1, x1
    isb
    mrs x1, sctlr_el1
    ldr x2, =0xC0001005         // MMU, caches, pointer signing with keys A and B
    orr x1, x1, x2
    msr sctlr_el1, x1
    isb
    adrp x0, stack_end
    mov sp, x0
    b main
.section .bss.table, "aw", @nobits
.balign 4096
table: .skip 4096
.balign 16384
.skip 1048576
stack_end: .skip 16
"#);

struct Serial;
impl Write for Serial { fn write_str(&mut self, s: &str) -> core::fmt::Result { for b in s.bytes() { unsafe { (0x0900_0000 as *mut u32).write_volatile(b as u32); } } Ok(()) } }

fn clock() -> u64 { let t; unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) t); } t }

/// Name, best time in ns, result: where the prototype finds them.
#[no_mangle] #[used]
static mut RESULTS: [[u64; 2]; work::ALL.len()] = [[0; 2]; work::ALL.len()];

#[no_mangle]
extern "C" fn main() -> ! {
    let hz: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz); }
    let heap = unsafe { core::slice::from_raw_parts_mut(0x5000_0000 as *mut u64, work::HEAP / 8) };
    for (i, (name, work, once)) in work::ALL.into_iter().enumerate() {
        let (mut best, mut result) = (u64::MAX, 0);
        for _ in 0..if once { 1 } else { work::ROUNDS } {
            let start = clock();
            result = work(heap);
            best = best.min(((clock() - start) as u128 * 1_000_000_000 / hz as u128) as u64);
        }
        unsafe { (&raw mut RESULTS[i]).write_volatile([best, result]); }
        let _ = writeln!(Serial, "{name}\t{best}\t{result:016x}");
    }
    unsafe { asm!("hvc #0", in("x0") 0x8400_0008u64); }   // power off
    loop {}
}

#[panic_handler]
fn panic(p: &core::panic::PanicInfo) -> ! { let _ = writeln!(Serial, "{p}"); unsafe { asm!("hvc #0", in("x0") 0x8400_0008u64); } loop {} }
