//! Proof for the VM engine: a write by the guest to a "doorbell" address wakes a device thread through an event,
//! without the virtual CPU leaving the guest for this program. Compared with handling each write as an exit.
//!
//! Found with Windows 11 build 26300, not tried on another:
//! - Once a guest has rung faster than the event was taken (`doorbell flood`), removing the doorbell or the partition
//!   never returns, and the process stays until Windows restarts. So with WHvRegisterPartitionDoorbellEvent and with
//!   notification ports, also when the processor is deleted first. After rings that were each answered, both return.
//! - The hypervisor decodes the write itself: `mov [bx], ax` rings, `mov [0], ax` (opcode A3) comes back as an exit.
#![allow(non_upper_case_globals)]   // the hypervisor's constants
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering::*};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Threading::*;

const CODE: u64 = 0x1000;
const ANSWER: u64 = 0x2000;
const BELL: u64 = 0xd0000;

/// Writes the bell `ecx` times.
const WRITES: &[u8] = &[0x89, 0x07, 0x66, 0x49, 0x75, 0xfa, 0xf4];
/// Writes the bell, then waits until the device thread has put `cx` at ANSWER; `ecx` times.
const ROUND_TRIPS: &[u8] = &[0x89, 0x07, 0x26, 0xa1, 0, 0, 0x39, 0xc8, 0x75, 0xf8, 0x66, 0x49, 0x75, 0xf2, 0xf4];

fn ok(hr: i32, what: &str) { assert!(hr >= 0, "{what}: {hr:#x}"); }

struct Vm { partition: WHV_PARTITION_HANDLE, ram: *mut u8 }

impl Vm {
    fn new() -> Vm {
        unsafe {
            let mut partition = 0;
            ok(WHvCreatePartition(&mut partition), "create");
            let cpus = 1u32;
            ok(WHvSetPartitionProperty(partition, WHvPartitionPropertyCodeProcessorCount, (&raw const cpus).cast(), 4), "processors");
            ok(WHvSetupPartition(partition), "setup");
            let ram = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            assert!(!ram.is_null());
            ok(WHvMapGpaRange(partition, ram.cast(), 0, 0x10000, WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagWrite | WHvMapGpaRangeFlagExecute), "map");
            ok(WHvCreateVirtualProcessor(partition, 0, 0), "processor");
            Vm { partition, ram }
        }
    }

    fn set(&self, name: WHV_REGISTER_NAME, value: WHV_REGISTER_VALUE) { unsafe { ok(WHvSetVirtualProcessorRegisters(self.partition, 0, &name, 1, &value), "register") } }

    /// Runs this real-mode program to its `hlt`; every write to the bell that comes here goes to `on_write`. Gives the number of exits.
    fn run(&self, code: &[u8], count: u32, mut on_write: impl FnMut()) -> u32 {
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.ram.add(CODE as usize), code.len());
            let segment = |base: u64, attributes: u16| {
                let mut s = WHV_X64_SEGMENT_REGISTER { Base: base, Limit: 0xffff, Selector: (base >> 4) as u16, ..Default::default() };
                s.Anonymous.Attributes = attributes;
                WHV_REGISTER_VALUE { Segment: s }
            };
            self.set(WHvX64RegisterCs, segment(0, 0x9b));
            self.set(WHvX64RegisterDs, segment(BELL, 0x93));
            self.set(WHvX64RegisterEs, segment(ANSWER, 0x93));
            self.set(WHvX64RegisterRip, WHV_REGISTER_VALUE { Reg64: CODE });
            self.set(WHvX64RegisterRcx, WHV_REGISTER_VALUE { Reg64: count as u64 });
            self.set(WHvX64RegisterRbx, WHV_REGISTER_VALUE { Reg64: 0 });
            self.set(WHvX64RegisterRflags, WHV_REGISTER_VALUE { Reg64: 2 });
            let mut exits = 0;
            loop {
                let mut exit = WHV_RUN_VP_EXIT_CONTEXT::default();
                ok(WHvRunVirtualProcessor(self.partition, 0, (&raw mut exit).cast(), size_of_val(&exit) as u32), "run");
                exits += 1;
                match exit.ExitReason {
                    WHvRunVpExitReasonX64Halt => return exits,
                    WHvRunVpExitReasonMemoryAccess => {
                        assert_eq!(exit.Anonymous.MemoryAccess.Gpa, BELL);
                        on_write();
                        self.set(WHvX64RegisterRip, WHV_REGISTER_VALUE { Reg64: exit.VpContext.Rip + 2 });   // past the write
                    }
                    other => panic!("exit {other} at {:#x}", exit.VpContext.Rip),
                }
            }
        }
    }

    fn answer(&self) -> &AtomicU16 { unsafe { &*self.ram.add(ANSWER as usize).cast() } }
}

struct Shared(HANDLE, *const AtomicU16);
unsafe impl Sync for Shared {}

/// A device thread that answers each ring while `work` runs. Gives how often it woke.
fn with_device(bell: HANDLE, answer: &AtomicU16, first: u32, work: impl FnOnce()) -> u32 {
    let (stop, woken, shared) = (AtomicBool::new(false), AtomicU32::new(0), Shared(bell, answer));
    std::thread::scope(|s| {
        s.spawn(|| unsafe {
            let shared = &shared;
            loop {
                WaitForSingleObject(shared.0, INFINITE);
                if stop.load(SeqCst) { return; }
                let n = woken.fetch_add(1, SeqCst);
                (*shared.1).store(first.wrapping_sub(n) as u16, SeqCst);
            }
        });
        work();
        std::thread::sleep(std::time::Duration::from_millis(50));
        stop.store(true, SeqCst);
        unsafe { SetEvent(bell); }
    });
    woken.into_inner()
}

fn main() {
    let mut port = std::ptr::null_mut();
    let vm = Vm::new();
    let bell = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    let matches = WHV_DOORBELL_MATCH_DATA { GuestAddress: BELL, Value: 0, Length: 0, _bitfield: 0 };   // any value, any size
    const WRITE_COUNT: u32 = 200_000;
    const TRIPS: u32 = 50_000;

    let flood = std::env::args().nth(1).as_deref() == Some("flood");
    for doorbell in [false, true] {
        println!("{}", if doorbell { "Doorbell" } else { "Exit for each write" });
        if doorbell {
            let mut about = WHV_NOTIFICATION_PORT_PARAMETERS { NotificationPortType: WHvNotificationPortTypeDoorbell, ..Default::default() };
            about.Anonymous.Doorbell = matches;
            unsafe { ok(WHvCreateNotificationPort(vm.partition, &about, bell, &mut port), "doorbell"); }
        }
        let ring = || unsafe { SetEvent(bell); };
        let (mut exits, mut each) = (0, 0.0);
        if flood || !doorbell {
            let woken = with_device(bell, vm.answer(), 0, || {
                let start = Instant::now();
                exits = vm.run(WRITES, WRITE_COUNT, ring);
                each = start.elapsed().as_secs_f64() * 1e6 / WRITE_COUNT as f64;
            });
            println!("  {WRITE_COUNT} writes: {exits} exits, device woken {woken} times, the virtual CPU loses {each:.2} us per write");
            assert!(woken > 0);
        }
        vm.answer().store(0, SeqCst);
        let woken = with_device(bell, vm.answer(), TRIPS, || {
            let start = Instant::now();
            exits = vm.run(ROUND_TRIPS, TRIPS, ring);
            each = start.elapsed().as_secs_f64() * 1e6 / TRIPS as f64;
        });
        println!("  {TRIPS} rings, each answered: {exits} exits, device woken {woken} times, {each:.2} us from ring to answer");
        assert_eq!(woken, TRIPS);
        assert_eq!(exits, if doorbell { 1 } else { TRIPS + 1 });
    }
    unsafe {
        ok(WHvDeleteNotificationPort(vm.partition, port), "delete doorbell");
        ok(WHvDeletePartition(vm.partition), "delete partition");
        CloseHandle(bell);
    }
}
