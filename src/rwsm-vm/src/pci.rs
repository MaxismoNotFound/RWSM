//! The PCI bus: configuration space, BARs and MSI-X.
use crate::bus::{get, put, Device};
use crate::hv::Machine;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};

/// Where the configuration space of every device is, 4 KB each.
pub const ECAM: u64 = 0xe000_0000;
pub const ECAM_SIZE: u64 = 0x1000_0000;

#[derive(Clone, Copy)]
pub enum Bar {
    Mem(u32),
    /// Takes two BARs.
    Mem64(u32),
    /// Memory that the VM uses directly.
    Ram(*const u8, u32),
}
unsafe impl Send for Bar {}
unsafe impl Sync for Bar {}

impl Bar {
    fn size(self) -> u32 { match self { Bar::Mem(n) | Bar::Mem64(n) | Bar::Ram(_, n) => n } }
}

struct Config { bytes: [u8; 256], writable: [u8; 256], mapped: [Option<u64>; 6] }

pub struct Function {
    machine: Weak<Machine>,
    config: Mutex<Config>,
    bars: [Option<Bar>; 6],
    pub registers: Option<Arc<dyn Device>>,
    msix: Option<(u8, Arc<Msix>)>,
    firmware_only: AtomicBool,
}

/// What a device is.
pub struct About { pub vendor: u16, pub device: u16, pub subsystem: (u16, u16), pub class: u32, pub revision: u8 }

const COMMAND: usize = 4;
/// The capability of a device with one interrupt as a message to a 64-bit address.
pub const MSI: [u8; 14] = [5, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

impl Function {
    /// `capabilities`: each as it stands in configuration space, without the pointer to the next.
    pub fn new(machine: &Arc<Machine>, about: About, bars: [Option<Bar>; 6], registers: Option<Arc<dyn Device>>, msix: Option<(u8, Arc<Msix>)>, capabilities: &[Vec<u8>]) -> Arc<Function> {
        let (mut b, mut w) = ([0u8; 256], [0u8; 256]);
        b[0..2].copy_from_slice(&about.vendor.to_le_bytes());
        b[2..4].copy_from_slice(&about.device.to_le_bytes());
        b[8..12].copy_from_slice(&(about.class << 8 | about.revision as u32).to_le_bytes());
        b[0x2c..0x2e].copy_from_slice(&about.subsystem.0.to_le_bytes());
        b[0x2e..0x30].copy_from_slice(&about.subsystem.1.to_le_bytes());
        w[COMMAND] = 0x07;
        w[COMMAND + 1] = 0x05;
        w[0x0c] = 0xff;
        w[0x3c] = 0xff;
        for (i, bar) in bars.iter().enumerate() {
            let Some(bar) = bar else { continue };
            let at = 0x10 + i * 4;
            b[at] = match bar { Bar::Mem(_) => 0, Bar::Mem64(_) => 4, Bar::Ram(..) => 8 };
            w[at..at + 4].copy_from_slice(&(!(bar.size() - 1) & !15).to_le_bytes());
            if matches!(bar, Bar::Mem64(_)) { w[at + 4..at + 8].fill(0xff); }
        }
        let msix_capability = msix.as_ref().map(|(bar, m)| {
            let mut c = vec![0x11, 0];
            c.extend((m.count() as u16 - 1).to_le_bytes());
            c.extend((*bar as u32).to_le_bytes());
            c.extend((PENDING as u32 | *bar as u32).to_le_bytes());
            c
        });
        let (mut at, mut pointer) = (0x40, 0x34);
        for c in msix_capability.iter().chain(capabilities) {
            b[at..at + c.len()].copy_from_slice(c);
            b[pointer] = at as u8;
            if c[0] == 0x11 { w[at + 3] = 0xc0; }
            if c[0] == MSI[0] { w[at + 2] = 1; w[at + 4] = 0xfc; w[at + 5..at + 14].fill(0xff); }
            pointer = at + 1;
            b[pointer] = 0;
            b[6] |= 0x10;
            at += (c.len() + 3) & !3;
        }
        Arc::new(Function { machine: Arc::downgrade(machine), config: Mutex::new(Config { bytes: b, writable: w, mapped: [None; 6] }), bars, registers, msix, firmware_only: AtomicBool::new(false) })
    }

    /// Only what runs before macOS's kernel can use it: the kernel sees a device that no driver knows. It can't just vanish: the kernel would put other devices where its memory is, which still has the picture during the start.
    pub fn only_for_firmware(&self) { self.firmware_only.store(true, Relaxed); }

    /// Changes configuration space after `new`: bytes and which bits the VM can write.
    pub fn with(self: Arc<Function>, offset: usize, bytes: &[u8], writable: &[u8]) -> Arc<Function> {
        let mut c = self.config.lock().unwrap();
        c.bytes[offset..offset + bytes.len()].copy_from_slice(bytes);
        c.writable[offset..offset + writable.len()].copy_from_slice(writable);
        drop(c);
        self
    }

    /// Sends the one interrupt of a device that has the capability `MSI`.
    pub fn message(&self) {
        let c = self.config.lock().unwrap();
        let mut at = c.bytes[0x34] as u64;
        while at != 0 && c.bytes[at as usize] != MSI[0] { at = c.bytes[at as usize + 1] as u64; }
        if at == 0 || c.bytes[at as usize + 2] & 1 == 0 { return; }
        if let Some(machine) = self.machine.upgrade() { machine.partition.message(get(&c.bytes, at + 4, 8), get(&c.bytes, at + 12, 2) as u32); }
    }

    /// Where the VM has put a BAR.
    pub fn place_of(&self, bar: usize) -> Option<u64> { self.config.lock().unwrap().mapped[bar] }

    fn read(&self, offset: u64, size: u8) -> u64 {
        let mut c = self.config.lock().unwrap();
        if self.firmware_only.load(Relaxed) && self.machine.upgrade().is_some_and(|m| m.kernel.load(Relaxed)) {
            self.firmware_only.store(false, Relaxed);
            put(&mut c.bytes, 2, 2, 0);
            put(&mut c.bytes, 9, 3, 0xff0000);   // of no class
        }
        get(&c.bytes, offset, size)
    }

    fn write(&self, offset: u64, size: u8, value: u64) {
        let mut c = self.config.lock().unwrap();
        let old = c.bytes;
        let mut new = old;
        put(&mut new, offset, size, value);
        for i in 0..256 { let w = c.writable[i]; c.bytes[i] = old[i] & !w | new[i] & w; }
        if c.bytes[COMMAND] != old[COMMAND] || c.bytes[0x10..0x28] != old[0x10..0x28] { self.place(&mut c); }
        if let Some((_, msix)) = &self.msix { msix.control(c.bytes[0x43]); }
    }

    /// Puts the BARs where the VM wants them.
    fn place(&self, c: &mut Config) {
        let Some(machine) = self.machine.upgrade() else { return };
        for (i, bar) in self.bars.iter().enumerate() {
            let Some(bar) = *bar else { continue };
            let at = 0x10 + i as u64 * 4;
            let (address, on) = match bar {
                Bar::Mem64(_) => (get(&c.bytes, at, 8) & !15, c.bytes[COMMAND] & 2 != 0),
                _ => (get(&c.bytes, at, 4) & !15, c.bytes[COMMAND] & 2 != 0),
            };
            let size = bar.size() as u64;
            // While its size is asked for, a BAR holds ones: no place for it.
            let wanted = Some(address).filter(|&a| on && a != 0 && a.checked_add(size).is_some_and(|end| end & 0xffff_ffff != 0 || end < 1 << 40) && a & 0xffff_ffff != !(size - 1) & 0xffff_ffff);
            if c.mapped[i] == wanted { continue; }
            let bus = &machine.memory;
            if let Some(old) = c.mapped[i] { if let Bar::Ram(..) = bar { machine.partition.unmap(old, size); } else { bus.remove(old, size, i as u8); } }
            if let Some(new) = wanted {
                match (bar, &self.msix, &self.registers) {
                    (Bar::Ram(memory, _), _, _) => machine.partition.map_watched(new, memory, size),
                    (_, Some((b, msix)), _) if *b as usize == i => bus.add(new, size, msix.clone(), i as u8),
                    (_, _, Some(registers)) => bus.add(new, size, registers.clone(), i as u8),
                    _ => {}
                }
            }
            c.mapped[i] = wanted;
        }
    }
}

/// Bus 0. Reached through ports 0xcf8 and 0xcfc and through ECAM.
#[derive(Default)]
pub struct Root { functions: Mutex<std::collections::BTreeMap<u32, Arc<Function>>>, address: Mutex<u32> }

pub const PORTS: u8 = 0;
pub const MEMORY: u8 = 1;

impl Root {
    pub fn add(&self, device: u32, function: u32, f: Arc<Function>) { self.functions.lock().unwrap().insert(device << 3 | function, f); }
    fn at(&self, bus_and_function: u32) -> Option<Arc<Function>> { self.functions.lock().unwrap().get(&bus_and_function).cloned() }
    pub fn clear(&self) { self.functions.lock().unwrap().clear(); }
}

impl Device for Root {
    fn read(&self, region: u8, offset: u64, size: u8) -> u64 {
        let (which, register) = if region == MEMORY { ((offset >> 12) as u32, offset & 0xfff) } else {
            let address = *self.address.lock().unwrap();
            if offset < 4 { return get(&address.to_le_bytes(), offset, size); }
            if address >> 31 == 0 { return u64::MAX; }
            (address >> 8 & 0xffff, (address & 0xfc) as u64 + (offset - 4))
        };
        self.at(which).map_or(u64::MAX, |f| f.read(register, size))
    }

    fn write(&self, region: u8, offset: u64, size: u8, value: u64) {
        let (which, register) = if region == MEMORY { ((offset >> 12) as u32, offset & 0xfff) } else {
            let mut address = self.address.lock().unwrap();
            if offset < 4 { if offset == 0 && size == 4 { *address = value as u32; } return; }
            if *address >> 31 == 0 { return; }
            (*address >> 8 & 0xffff, (*address & 0xfc) as u64 + (offset - 4))
        };
        if let Some(f) = self.at(which) { f.write(register, size, value); }
    }
}

/// Where in the BAR the waiting messages are listed; the table is at its start.
const PENDING: u64 = 0x800;
/// The size of that BAR.
pub const MSIX_BAR: u32 = 0x1000;

/// A device's interrupts: messages whose address and data macOS chooses.
pub struct Msix { machine: Weak<Machine>, state: Mutex<Messages> }
struct Messages { table: Vec<[u32; 4]>, pending: u64, on: bool, masked: bool }

impl Msix {
    pub fn new(machine: &Arc<Machine>, count: usize) -> Arc<Msix> {
        assert!(count <= 64);
        Arc::new(Msix { machine: Arc::downgrade(machine), state: Mutex::new(Messages { table: vec![[0, 0, 0, 1]; count], pending: 0, on: false, masked: false }) })
    }
    fn count(&self) -> usize { self.state.lock().unwrap().table.len() }

    /// The upper byte of the capability's control word.
    fn control(&self, byte: u8) { let mut s = self.state.lock().unwrap(); (s.on, s.masked) = (byte & 0x80 != 0, byte & 0x40 != 0); self.deliver(&mut s); }

    pub fn fire(&self, vector: u16) {
        let mut s = self.state.lock().unwrap();
        if !s.on || vector as usize >= s.table.len() { return; }   // firmware asks the devices instead
        s.pending |= 1 << vector;
        self.deliver(&mut s);
    }

    fn deliver(&self, s: &mut Messages) {
        if !s.on || s.masked || s.pending == 0 { return; }
        let Some(machine) = self.machine.upgrade() else { return };
        for i in 0..s.table.len() {
            if s.pending >> i & 1 != 0 && s.table[i][3] & 1 == 0 {
                s.pending &= !(1 << i);
                machine.partition.message((s.table[i][1] as u64) << 32 | s.table[i][0] as u64, s.table[i][2]);
            }
        }
    }
}

impl Device for Msix {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        if offset >= PENDING { return get(&s.pending.to_le_bytes(), offset - PENDING, size); }
        let word = |at: u64| s.table.get(at as usize / 16).map_or(0, |e| e[at as usize / 4 % 4]) as u64;
        (word(offset) | word(offset + 4) << 32) >> (offset % 4 * 8)
    }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        let mut s = self.state.lock().unwrap();
        if offset % 4 != 0 || size < 4 { return; }
        for i in 0..size as u64 / 4 { if let Some(e) = s.table.get_mut((offset / 16) as usize) { e[((offset / 4 + i) % 4) as usize] = (value >> (i * 32)) as u32; } }
        self.deliver(&mut s);
    }
}
