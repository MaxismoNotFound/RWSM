//! Windows' hypervisor: the partition, its virtual processors and what they stop for.
#![allow(non_upper_case_globals)]   // the hypervisor's constants
use crate::{bus::{ones, Bus}, cpu, mem::Ram};
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Hypervisor::*;

/// Why the VM ended.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum End { Off, Reset, Crash }

pub struct Partition(WHV_PARTITION_HANDLE);

fn ok(hr: i32, what: &str) -> Result<(), String> { if hr >= 0 { Ok(()) } else { Err(format!("Windows' hypervisor: {what} failed ({hr:#010x})")) } }

/// The hypervisor wants registers at multiples of 16 bytes, which windows-sys's type doesn't say.
#[repr(C, align(16))]
struct Aligned<const N: usize>([WHV_REGISTER_VALUE; N]);

impl Partition {
    fn property<T>(&self, code: WHV_PARTITION_PROPERTY_CODE, value: &[T], what: &str) -> Result<(), String> {
        ok(unsafe { WHvSetPartitionProperty(self.0, code, value.as_ptr().cast(), size_of_val(value) as u32) }, what)
    }

    pub fn new(cpus: u32) -> Result<Partition, String> {
        let mut handle = 0;
        ok(unsafe { WHvCreatePartition(&mut handle) }, "making a VM")?;
        let p = Partition(handle);
        p.property(WHvPartitionPropertyCodeProcessorCount, &[cpus], "setting the processors")?;
        p.property(WHvPartitionPropertyCodeLocalApicEmulationMode, &[WHvX64LocalApicEmulationModeX2Apic], "setting the interrupt controllers")?;
        const CPUID_AND_MSR: u64 = 1 | 1 << 1;
        p.property(WHvPartitionPropertyCodeExtendedVmExits, &[CPUID_AND_MSR], "setting the exits")?;
        p.property(WHvPartitionPropertyCodeCpuidExitList, &cpu::leaves(), "setting the CPUID leaves")?;
        ok(unsafe { WHvSetupPartition(handle) }, "setting up the VM")?;
        for i in 0..cpus {
            ok(unsafe { WHvCreateVirtualProcessor(handle, i, 0) }, "making a processor")?;
            // The other processors wait for the first one to start them.
            if i > 0 { p.set(i, [WHvRegisterInternalActivityState], [1])?; }
        }
        // The first one starts at the end of the flash, 16 bytes below 4 GB.
        let mut code = Aligned([WHV_REGISTER_VALUE::default()]);
        ok(unsafe { WHvGetVirtualProcessorRegisters(handle, 0, &WHvX64RegisterCs, 1, code.0.as_mut_ptr()) }, "reading registers")?;
        code.0[0].Segment.Base = 0xffff_0000;
        ok(unsafe { WHvSetVirtualProcessorRegisters(handle, 0, &WHvX64RegisterCs, 1, code.0.as_ptr()) }, "setting registers")?;
        Ok(p)
    }

    /// Maps memory of this process. `writable` false: writes come to the bus.
    pub fn map(&self, address: u64, memory: *const u8, size: u64, writable: bool) { self.map_as(address, memory, size, if writable { WHvMapGpaRangeFlagWrite } else { 0 }); }
    /// Maps memory whose changes `changed` tells.
    pub fn map_watched(&self, address: u64, memory: *const u8, size: u64) { self.map_as(address, memory, size, WHvMapGpaRangeFlagWrite | WHvMapGpaRangeFlagTrackDirtyPages); }
    fn map_as(&self, address: u64, memory: *const u8, size: u64, more: WHV_MAP_GPA_RANGE_FLAGS) {
        let flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute | more;
        if let Err(why) = ok(unsafe { WHvMapGpaRange(self.0, memory.cast(), address, size, flags) }, "mapping memory") { crate::note!("{why} at {address:#x}+{size:#x}"); }
    }
    pub fn unmap(&self, address: u64, size: u64) { unsafe { WHvUnmapGpaRange(self.0, address, size); } }

    /// Which pages of a watched range were written since the last time, a bit each. None: it isn't known.
    pub fn changed(&self, address: u64, pages: usize) -> Option<Vec<u64>> {
        let mut bits = vec![0u64; pages.div_ceil(64)];
        (unsafe { WHvQueryGpaRangeDirtyBitmap(self.0, address, pages as u64 * 4096, bits.as_mut_ptr(), size_of_val(&bits[..]) as u32) } >= 0).then_some(bits)
    }

    pub fn set<const N: usize>(&self, cpu: u32, names: [WHV_REGISTER_NAME; N], values: [u64; N]) -> Result<(), String> {
        let values = Aligned(values.map(|v| WHV_REGISTER_VALUE { Reg64: v }));
        ok(unsafe { WHvSetVirtualProcessorRegisters(self.0, cpu, names.as_ptr(), N as u32, values.0.as_ptr()) }, "setting registers")
    }
    pub fn get<const N: usize>(&self, cpu: u32, names: [WHV_REGISTER_NAME; N]) -> [u64; N] {
        let mut values = Aligned([WHV_REGISTER_VALUE::default(); N]);
        unsafe { WHvGetVirtualProcessorRegisters(self.0, cpu, names.as_ptr(), N as u32, values.0.as_mut_ptr()); values.0.map(|v| v.Reg64) }
    }

    /// Sends an interrupt as a PCI device's message does.
    pub fn message(&self, address: u64, data: u32) {
        let kind = match data >> 8 & 7 { 7 => 0, k => k } as u64;
        let level = (data >> 15 & 1) as u64;
        self.interrupt((address >> 12 & 0xff) as u32, address & 4 != 0, kind, level != 0, data & 0xff);
    }

    pub fn interrupt(&self, destination: u32, logical: bool, kind: u64, level: bool, vector: u32) {
        let control = WHV_INTERRUPT_CONTROL { _bitfield: kind | (logical as u64) << 8 | (level as u64) << 12, Destination: destination, Vector: vector };
        // It fails when no processor takes it, as on a real bus.
        unsafe { WHvRequestInterrupt(self.0, &control, size_of_val(&control) as u32); }
    }

    fn cancel(&self, cpu: u32) { unsafe { WHvCancelRunVirtualProcessor(self.0, cpu, 0); } }
}

impl Drop for Partition { fn drop(&mut self) { unsafe { WHvDeletePartition(self.0); } } }

/// Ends or pauses the VM from any thread.
#[derive(Default)]
pub struct Stop { state: Mutex<Going>, changed: Condvar }
/// `held`: how many processors wait because the VM is paused.
#[derive(Default)]
struct Going { end: Option<End>, paused: bool, held: u32 }

impl Stop {
    pub fn set(&self, end: End) { self.state.lock().unwrap().end.get_or_insert(end); self.changed.notify_all(); }
    /// Why it ended, if it does within this time.
    pub fn wait(&self, time: Duration) -> Option<End> { self.changed.wait_timeout_while(self.state.lock().unwrap(), time, |s| s.end.is_none()).unwrap().0.end }

    pub fn paused(&self) -> bool { self.state.lock().unwrap().paused }
    pub fn pause(&self, on: bool) { self.state.lock().unwrap().paused = on; self.changed.notify_all(); }
    fn held(&self) -> u32 { self.state.lock().unwrap().held }

    /// Holds a processor while the VM is paused. False: the VM ended.
    fn goes_on(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.paused && s.end.is_none() {
            s.held += 1;
            s = self.changed.wait_while(s, |s| s.paused && s.end.is_none()).unwrap();
            s.held -= 1;
        }
        s.end.is_none()
    }
}

/// What the virtual processors run in.
pub struct Machine {
    pub partition: Partition,
    pub ram: Ram,
    pub ports: Bus,
    pub memory: Bus,
    pub stop: Stop,
    pub cpus: u32,
    pub clock: cpu::Clock,
    /// Called with the vector of a level interrupt that macOS has finished.
    pub on_eoi: std::sync::OnceLock<Box<dyn Fn(u32) + Send + Sync>>,
    seen: Mutex<HashSet<(&'static str, u64)>>,
    /// macOS's kernel runs: it is in the upper half of the addresses, where the firmware and its loader never are.
    pub kernel: AtomicBool,
}

impl Machine {
    pub fn new(cpus: u32, memory: u64) -> Result<Machine, String> {
        let m = Machine {
            partition: Partition::new(cpus)?, ram: Ram::new(memory), ports: Bus::default(), memory: Bus::default(), stop: Stop::default(), cpus,
            clock: cpu::Clock::of_this_pc(), on_eoi: Default::default(), seen: Default::default(), kernel: AtomicBool::new(false),
        };
        for (address, block, size) in m.ram.blocks() { m.partition.map(address, block, size, true); }
        Ok(m)
    }

    /// Notes something unknown once.
    fn once(&self, what: &'static str, which: u64, detail: impl FnOnce() -> String) { if self.seen.lock().unwrap().insert((what, which)) { crate::note!("{what} {which:#x}{}", detail()); } }

    fn port_read(&self, port: u16, size: u8) -> u64 {
        self.ports.read(port as u64, size).unwrap_or_else(|| { self.once("read of unknown port", port as u64, String::new); ones(size) })
    }
    fn port_write(&self, port: u16, size: u8, value: u64) {
        if !self.ports.write(port as u64, size, value) { self.once("write to unknown port", port as u64, || format!(": {value:#x}")); }
    }

    fn memory_read(&self, address: u64, size: u8) -> u64 {
        if let Some(p) = self.ram.at(address, size as u64) { let mut b = [0; 8]; unsafe { std::ptr::copy_nonoverlapping(p, b.as_mut_ptr(), size as usize); } return u64::from_le_bytes(b); }
        self.memory.read(address, size).unwrap_or_else(|| { self.once("read of unknown memory", address & !0xfff, String::new); ones(size) })
    }
    fn memory_write(&self, address: u64, size: u8, value: u64) {
        if self.ram.write(address, &value.to_le_bytes()[..size as usize]) { return; }
        if !self.memory.write(address, size, value) { self.once("write to unknown memory", address & !0xfff, || format!(": {value:#x}")); }
    }

    /// Runs one virtual processor until the VM ends.
    pub fn run(self: &Arc<Machine>, cpu: u32) {
        let p = &self.partition;
        let callbacks = WHV_EMULATOR_CALLBACKS {
            Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32, Reserved: 0, WHvEmulatorIoPortCallback: Some(on_port), WHvEmulatorMemoryCallback: Some(on_memory),
            WHvEmulatorGetVirtualProcessorRegisters: Some(get_registers), WHvEmulatorSetVirtualProcessorRegisters: Some(set_registers), WHvEmulatorTranslateGvaPage: Some(translate),
        };
        let mut emulator = std::ptr::null_mut();
        if let Err(why) = ok(unsafe { WHvEmulatorCreateEmulator(&callbacks, &mut emulator) }, "making the emulator") { crate::note!("{why}"); self.stop.set(End::Crash); return; }
        let context = (self.as_ref(), cpu);
        let context = (&raw const context).cast::<c_void>();
        while self.stop.goes_on() {
            let mut exit = WHV_RUN_VP_EXIT_CONTEXT::default();
            if let Err(why) = ok(unsafe { WHvRunVirtualProcessor(p.0, cpu, (&raw mut exit).cast(), size_of_val(&exit) as u32) }, "running") { crate::note!("processor {cpu}: {why}"); self.stop.set(End::Crash); break; }
            let vp = &exit.VpContext;
            let next = vp.Rip.wrapping_add((vp._bitfield & 15) as u64);
            crate::stats::exit(exit.ExitReason);
            if vp.Rip >> 63 != 0 && !self.kernel.load(Relaxed) { self.kernel.store(true, Relaxed); }
            unsafe { match exit.ExitReason {
                WHvRunVpExitReasonMemoryAccess => {
                    let mut status = WHV_EMULATOR_STATUS::default();
                    let hr = WHvEmulatorTryMmioEmulation(emulator, context, vp, &exit.Anonymous.MemoryAccess, &mut status);
                    if hr < 0 || status.AsUINT32 & 1 == 0 { self.crash(cpu, &exit, &format!("an instruction can't be emulated ({hr:#x}, {:#x})", status.AsUINT32)); break; }
                }
                WHvRunVpExitReasonX64IoPortAccess => {
                    let io = &exit.Anonymous.IoPortAccess;
                    let about = io.AccessInfo.AsUINT32;
                    let size = (about >> 1 & 7) as u8;
                    if about & (1 << 4) != 0 {   // a string instruction
                        let mut status = WHV_EMULATOR_STATUS::default();
                        let hr = WHvEmulatorTryIoEmulation(emulator, context, vp, io, &mut status);
                        if hr < 0 || status.AsUINT32 & 1 == 0 { self.crash(cpu, &exit, "a string port instruction can't be emulated"); break; }
                    } else if about & 1 != 0 {
                        // The instruction is over before the device acts, as the device may end the VM.
                        let _ = p.set(cpu, [WHvX64RegisterRip], [next]);
                        self.port_write(io.PortNumber, size, io.Rax & ones(size));
                    } else {
                        let read = self.port_read(io.PortNumber, size);
                        let rax = if size == 4 { read } else { io.Rax & !ones(size) | read };
                        let _ = p.set(cpu, [WHvX64RegisterRip, WHvX64RegisterRax], [next, rax]);
                    }
                }
                WHvRunVpExitReasonX64Cpuid => {
                    let c = &exit.Anonymous.CpuidAccess;
                    let own = [c.DefaultResultRax as u32, c.DefaultResultRbx as u32, c.DefaultResultRcx as u32, c.DefaultResultRdx as u32];
                    let r = cpu::cpuid(c.Rax as u32, c.Rcx as u32, own, cpu, self.cpus, &self.clock);
                    let _ = p.set(cpu, [WHvX64RegisterRip, WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx], [next, r[0] as u64, r[1] as u64, r[2] as u64, r[3] as u64]);
                }
                WHvRunVpExitReasonX64MsrAccess => {
                    let m = &exit.Anonymous.MsrAccess;
                    if m.AccessInfo.AsUINT32 & 1 != 0 {
                        self.once("write to unknown MSR", m.MsrNumber as u64, || format!(": {:#x}", m.Rdx << 32 | m.Rax & 0xffff_ffff));
                        let _ = p.set(cpu, [WHvX64RegisterRip], [next]);
                    } else {
                        let v = cpu::msr(m.MsrNumber, self.cpus, &self.clock).unwrap_or_else(|| { self.once("read of unknown MSR", m.MsrNumber as u64, String::new); 0 });
                        let _ = p.set(cpu, [WHvX64RegisterRip, WHvX64RegisterRax, WHvX64RegisterRdx], [next, v & 0xffff_ffff, v >> 32]);
                    }
                }
                WHvRunVpExitReasonX64ApicEoi => if let Some(done) = self.on_eoi.get() { done(exit.Anonymous.ApicEoi.InterruptVector); },
                WHvRunVpExitReasonX64Halt => std::thread::sleep(std::time::Duration::from_millis(1)),   // the hypervisor waits itself; just in case
                WHvRunVpExitReasonCanceled => {}
                WHvRunVpExitReasonUnrecoverableException => { self.crash(cpu, &exit, "triple fault"); break; }
                _ => { self.crash(cpu, &exit, "unexpected exit"); break; }
            } }
        }
        unsafe { WHvEmulatorDestroyEmulator(emulator); }
    }

    fn crash(&self, cpu: u32, exit: &WHV_RUN_VP_EXIT_CONTEXT, why: &str) {
        let r = self.partition.get(cpu, [WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx, WHvX64RegisterRsi, WHvX64RegisterRdi, WHvX64RegisterRsp, WHvX64RegisterCr0, WHvX64RegisterCr2, WHvX64RegisterCr3, WHvX64RegisterCr4]);
        let access = unsafe { exit.Anonymous.MemoryAccess };
        crate::note!("processor {cpu}: {why}: exit {:#x} at {:#x}, cs {:#x}, address {:#x} (linear {:#x}), instruction {:02x?}, registers {r:x?}", exit.ExitReason, exit.VpContext.Rip, exit.VpContext.Cs.Base,
            access.Gpa, access.Gva, &access.InstructionBytes[..access.InstructionByteCount.min(16) as usize]);
        self.stop.set(End::Crash);
    }

    /// Gets every processor out of the guest, so that its thread sees that the VM ended.
    pub fn cancel_all(&self) { for i in 0..self.cpus { self.partition.cancel(i); } }

    /// Stops every processor. The VM's clocks go on, as this PC's do: macOS has the right time afterwards.
    pub fn pause(&self) -> Result<(), String> {
        self.stop.pause(true);
        let since = Instant::now();
        // Again and again, as a processor may just be on its way into the VM.
        while self.stop.held() < self.cpus && self.stop.wait(Duration::ZERO).is_none() {
            if since.elapsed() > Duration::from_secs(3) { self.stop.pause(false); return Err("a processor doesn't stop".into()); }
            self.cancel_all();
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

// Called by Windows' instruction emulator, on the processor's own thread.
unsafe fn from<'a>(context: *const c_void) -> &'a (&'a Machine, u32) { unsafe { &*context.cast() } }

unsafe extern "system" fn on_port(context: *const c_void, access: *mut WHV_EMULATOR_IO_ACCESS_INFO) -> i32 {
    let (m, a) = unsafe { (from(context).0, &mut *access) };
    if a.Direction == 0 { a.Data = m.port_read(a.Port, a.AccessSize as u8) as u32; } else { m.port_write(a.Port, a.AccessSize as u8, a.Data as u64); }
    0
}
unsafe extern "system" fn on_memory(context: *const c_void, access: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO) -> i32 {
    let (m, a) = unsafe { (from(context).0, &mut *access) };
    if a.Direction == 0 { a.Data = m.memory_read(a.GpaAddress, a.AccessSize).to_le_bytes(); } else { m.memory_write(a.GpaAddress, a.AccessSize, u64::from_le_bytes(a.Data)); }
    0
}
unsafe extern "system" fn get_registers(context: *const c_void, names: *const WHV_REGISTER_NAME, count: u32, values: *mut WHV_REGISTER_VALUE) -> i32 {
    let (m, cpu) = unsafe { from(context) };
    unsafe { WHvGetVirtualProcessorRegisters(m.partition.0, *cpu, names, count, values) }
}
unsafe extern "system" fn set_registers(context: *const c_void, names: *const WHV_REGISTER_NAME, count: u32, values: *const WHV_REGISTER_VALUE) -> i32 {
    let (m, cpu) = unsafe { from(context) };
    unsafe { WHvSetVirtualProcessorRegisters(m.partition.0, *cpu, names, count, values) }
}
unsafe extern "system" fn translate(context: *const c_void, gva: u64, flags: WHV_TRANSLATE_GVA_FLAGS, result: *mut WHV_TRANSLATE_GVA_RESULT_CODE, gpa: *mut u64) -> i32 {
    let (m, cpu) = unsafe { from(context) };
    let mut r = WHV_TRANSLATE_GVA_RESULT::default();
    let hr = unsafe { WHvTranslateGva(m.partition.0, *cpu, gva, flags, &mut r, gpa) };
    unsafe { *result = r.ResultCode; }
    hr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_processors_while_paused() {
        let stop = Stop::default();
        assert!(stop.goes_on() && !stop.paused());
        std::thread::scope(|s| {
            stop.pause(true);
            let going = [s.spawn(|| stop.goes_on()), s.spawn(|| stop.goes_on())];
            while stop.held() < 2 { std::thread::yield_now(); }
            stop.pause(false);
            assert!(going.map(|t| t.join().unwrap()) == [true; 2] && stop.held() == 0);
            // The end reaches a paused VM too.
            stop.pause(true);
            let last = s.spawn(|| stop.goes_on());
            while stop.held() < 1 { std::thread::yield_now(); }
            stop.set(End::Off);
            assert!(!last.join().unwrap() && stop.wait(Duration::ZERO) == Some(End::Off));
        });
    }
}
