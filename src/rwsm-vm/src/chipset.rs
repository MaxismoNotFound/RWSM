//! The small parts of an Intel Q35 PC: interrupt controllers, timers, clock, power, SMC.
use crate::bus::{get, put, Device};
use crate::clock::{Alarm, Counter};
use crate::hv::{End, Machine};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The I/O APIC: 24 lines, each sent on as macOS tells it.
pub struct IoApic { machine: Weak<Machine>, state: Mutex<Lines> }
struct Lines { select: u32, entries: [u64; 24], high: u32 }

const MASKED: u64 = 1 << 16;
const LEVEL: u64 = 1 << 15;
const REMOTE_IRR: u64 = 1 << 14;

impl IoApic {
    pub const ADDRESS: u64 = 0xfec0_0000;
    pub fn new(machine: &Arc<Machine>) -> Arc<IoApic> { Arc::new(IoApic { machine: Arc::downgrade(machine), state: Mutex::new(Lines { select: 0, entries: [MASKED; 24], high: 0 }) }) }

    /// Sets a line's level.
    pub fn line(&self, line: usize, high: bool) {
        let mut s = self.state.lock().unwrap();
        let before = s.high;
        s.high = if high { before | 1 << line } else { before & !(1 << line) };
        if high && (s.entries[line] & LEVEL != 0 || before >> line & 1 == 0) { self.send(&mut s, line); }
    }
    pub fn pulse(&self, line: usize) { self.line(line, true); self.line(line, false); }

    fn send(&self, s: &mut Lines, line: usize) {
        let e = s.entries[line];
        if e & MASKED != 0 || e & LEVEL != 0 && e & REMOTE_IRR != 0 { return; }
        if e & LEVEL != 0 { s.entries[line] |= REMOTE_IRR; }
        if let Some(m) = self.machine.upgrade() { m.partition.interrupt((e >> 56) as u32, e & 1 << 11 != 0, e >> 8 & 7, e & LEVEL != 0, e as u32 & 0xff); }
    }

    /// macOS has finished this vector: a line that is still high interrupts again.
    pub fn finished(&self, vector: u32) {
        let mut s = self.state.lock().unwrap();
        for i in 0..24 {
            if s.entries[i] & 0xff == vector as u64 && s.entries[i] & (LEVEL | REMOTE_IRR) == LEVEL | REMOTE_IRR {
                s.entries[i] &= !REMOTE_IRR;
                if s.high >> i & 1 != 0 { self.send(&mut s, i); }
            }
        }
    }
}

impl Device for IoApic {
    fn read(&self, _: u8, offset: u64, _: u8) -> u64 {
        let s = self.state.lock().unwrap();
        match (offset, s.select) {
            (0, select) => select as u64,
            (0x10, 0 | 2) => 0,
            (0x10, 1) => 23 << 16 | 0x20,
            (0x10, r @ 0x10..=0x3f) => s.entries[(r as usize - 0x10) / 2] >> (r % 2 * 32) & 0xffff_ffff,
            _ => 0,
        }
    }
    fn write(&self, _: u8, offset: u64, _: u8, value: u64) {
        let mut s = self.state.lock().unwrap();
        match (offset, s.select) {
            (0, _) => s.select = value as u32 & 0xff,
            (0x10, r @ 0x10..=0x3f) => {
                let i = (r as usize - 0x10) / 2;
                let old = s.entries[i];
                s.entries[i] = if r % 2 == 1 { old & 0xffff_ffff | value << 32 } else { old & !0xffff_ffff | value & 0xffff_ffff & !(REMOTE_IRR | 1 << 12) | old & REMOTE_IRR };
                if s.entries[i] & LEVEL == 0 { s.entries[i] &= !REMOTE_IRR; }
                if s.entries[i] & LEVEL != 0 && s.high >> i & 1 != 0 { self.send(&mut s, i); }
            }
            (0x40, _) => { drop(s); self.finished(value as u32 & 0xff); }
            _ => {}
        }
    }
}

/// The high precision event timer: a counter at 100 MHz and three comparators.
pub struct Hpet { counter: Counter, state: Mutex<HpetState>, alarm: std::sync::OnceLock<Alarm>, io: Arc<IoApic> }
struct HpetState { config: u64, status: u64, base: u64, since: u64, timers: [HpetTimer; 3] }
#[derive(Clone, Copy, Default)]
struct HpetTimer { config: u64, at: u64, period: u64 }

impl Hpet {
    pub const ADDRESS: u64 = 0xfed0_0000;
    /// Three 64-bit timers, 10 ns a tick, and the old timer lines can be replaced.
    pub const ABOUT: u64 = 10_000_000 << 32 | 0x8086 << 16 | 1 << 15 | 1 << 13 | 2 << 8 | 1;

    pub fn new(io: &Arc<IoApic>) -> Arc<Hpet> {
        let h = Arc::new(Hpet { counter: Counter::new(100_000_000), state: Mutex::new(HpetState { config: 0, status: 0, base: 0, since: 0, timers: Default::default() }), alarm: Default::default(), io: io.clone() });
        let weak = Arc::downgrade(&h);
        let _ = h.alarm.set(Alarm::new(move || if let Some(h) = weak.upgrade() { h.ring(); }));
        h
    }

    fn now(&self, s: &HpetState) -> u64 { if s.config & 1 != 0 { s.base.wrapping_add(self.counter.now() - s.since) } else { s.base } }

    fn ring(&self) {
        let mut s = self.state.lock().unwrap();
        let now = self.now(&s);
        for i in 0..3 {
            let t = s.timers[i];
            if s.config & 1 == 0 || t.config & 4 == 0 || t.at == u64::MAX || now < t.at { continue; }
            s.timers[i].at = if t.config & 8 != 0 && t.period > 0 { t.at + ((now - t.at) / t.period + 1) * t.period } else { u64::MAX };
            let line = match (s.config & 2 != 0, i) { (true, 0) => 2, (true, 1) => 8, _ => (t.config >> 9 & 31) as usize };
            if line >= 24 { continue; }
            if t.config & 2 != 0 { s.status |= 1 << i; self.io.line(line, true); } else { self.io.pulse(line); }
        }
        self.plan(&s);
    }

    fn plan(&self, s: &HpetState) {
        let next = s.timers.iter().filter(|t| s.config & 1 != 0 && t.config & 4 != 0 && t.at != u64::MAX).map(|t| t.at).min();
        if let Some(alarm) = self.alarm.get() { alarm.set(next.map(|at| Instant::now() + self.counter.until(at.saturating_sub(self.now(s))))); }
    }
}

impl Device for Hpet {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        let whole = match offset & !7 {
            0 => Hpet::ABOUT,
            0x10 => s.config,
            0x20 => s.status,
            0xf0 => self.now(&s),
            at @ 0x100..=0x15f => {
                let t = &s.timers[(at as usize - 0x100) / 0x20];
                match at & 0x18 { 0 => t.config | 1 << 4 | 1 << 5 | 0x00ff_0000 << 32, 8 => t.at, _ => 0 }   // lines 16 to 23
            }
            _ => 0,
        };
        get(&whole.to_le_bytes(), offset & 7, size)
    }

    fn write(&self, region: u8, offset: u64, size: u8, value: u64) {
        let mut whole = self.read(region, offset & !7, 8).to_le_bytes();
        put(&mut whole, offset & 7, size, value);
        let v = u64::from_le_bytes(whole);
        let mut s = self.state.lock().unwrap();
        match offset & !7 {
            0x10 => { let now = self.now(&s); s.base = now; s.since = self.counter.now(); s.config = v & 3; }
            0x20 => for i in 0..3 {
                // Writing a one ends the interrupt.
                if get(&value.to_le_bytes(), 0, size) << (offset & 7) * 8 >> i & s.status >> i & 1 != 0 { s.status &= !(1 << i); self.io.line((s.timers[i].config >> 9 & 31).min(23) as usize, false); }
            },
            0xf0 => { s.base = v; s.since = self.counter.now(); }
            at @ 0x100..=0x15f => {
                let on = &mut s.timers[(at as usize - 0x100) / 0x20];
                match at & 0x18 {
                    0 => on.config = v & 0x3f4e,
                    8 if on.config & 8 == 0 => on.at = v,
                    8 if on.config & 1 << 6 != 0 => { on.at = v; on.config &= !(1 << 6); }
                    8 => on.period = v,
                    _ => {}
                }
            }
            _ => {}
        }
        self.plan(&s);
    }
}

/// The old PC's parts that software still looks at, by their ports.
pub struct Legacy { machine: Weak<Machine>, io: Arc<IoApic>, smc: Smc, pm_timer: Counter, pit: Mutex<Pit>, state: Mutex<LegacyState>, line: Mutex<String>, gpe: AtomicU32, scratch: AtomicU64 }
struct LegacyState { serial: [u8; 8], cmos: u8, pic: [u8; 2], pm1_status: u16, pm1_enable: u16, pm1_control: u16, port_61: u8 }
struct Pit { counter: Counter, channels: [PitChannel; 3] }
#[derive(Clone, Copy, Default)]
struct PitChannel { mode: u8, access: u8, reload: u32, start: u64, latch: Option<u16>, high: bool, low: u8 }

/// The groups of ports.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Port { Pic1, Pit, Speaker, Cmos, Pic2, Power, Smc, Reset, Debug, Serial, Other }
const PORTS: [(Port, u64, u64); 12] = [(Port::Pic1, 0x20, 2), (Port::Pit, 0x40, 4), (Port::Speaker, 0x61, 1), (Port::Cmos, 0x70, 4), (Port::Pic2, 0xa0, 2), (Port::Power, Legacy::POWER, 0x80), (Port::Smc, 0x300, 0x20),
    (Port::Reset, 0xcf9, 1), (Port::Debug, 0x402, 1), (Port::Serial, 0x3f8, 8), (Port::Other, 0x80, 1), (Port::Other, 0xb2, 2)];

/// Bits of the power management registers.
const POWER_BUTTON: u16 = 1 << 8;
const ACPI_ON: u16 = 1;
pub const OFF: u8 = 5;

impl Legacy {
    /// Where OVMF puts the power management registers of this chipset.
    pub const POWER: u64 = 0x600;

    pub fn new(machine: &Arc<Machine>, io: &Arc<IoApic>, smc_key: &str) -> Arc<Legacy> {
        let l = Arc::new(Legacy {
            machine: Arc::downgrade(machine), io: io.clone(), smc: Smc::new(smc_key), pm_timer: Counter::new(3_579_545), pit: Mutex::new(Pit { counter: Counter::new(1_193_182), channels: Default::default() }),
            state: Mutex::new(LegacyState { serial: [0; 8], cmos: 0, pic: [0xff; 2], pm1_status: 0, pm1_enable: 0, pm1_control: ACPI_ON, port_61: 0 }), line: Default::default(), gpe: AtomicU32::new(0), scratch: AtomicU64::new(0),
        });
        for (kind, start, size) in PORTS { machine.ports.add(start, size, l.clone(), kind as u8); }
        l
    }

    pub fn power_button(&self) {
        let mut s = self.state.lock().unwrap();
        s.pm1_status |= POWER_BUTTON;
        self.tell(&s);
    }

    /// Power events interrupt until macOS has cleared them.
    fn tell(&self, s: &LegacyState) { self.io.line(9, s.pm1_status & s.pm1_enable != 0); }

    fn cmos(&self, index: u8) -> u8 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (days, seconds) = (now / 86400, now % 86400);
        let (year, month, day) = date(days);
        let bcd = |n: u64| (n / 10 % 10 << 4 | n % 10) as u8;
        let memory = self.machine.upgrade().map_or((0, 0), |m| (m.ram.low(), m.ram.high()));
        match index {
            0 => bcd(seconds % 60),
            2 => bcd(seconds / 60 % 60),
            4 => bcd(seconds / 3600),
            6 => ((days + 4) % 7 + 1) as u8,
            7 => bcd(day),
            8 => bcd(month),
            9 => bcd(year),
            0x32 => bcd(year / 100),
            0x0a => 0x26,
            0x0b => 0x02,   // 24 hours, decimal digits
            0x0d => 0x80,   // the battery is good
            // Memory above 16 MB in 64 KB, and above 4 GB.
            0x34 | 0x35 => ((memory.0 - (16 << 20)) >> 16 >> ((index - 0x34) * 8)) as u8,
            0x5b..=0x5d => (memory.1 >> 16 >> ((index - 0x5b) * 8)) as u8,
            _ => 0,
        }
    }

    /// Firmware's messages, a line at a time.
    fn debug(&self, c: u8) {
        let mut line = self.line.lock().unwrap();
        if c == b'\n' || line.len() > 300 { crate::note!("| {}", line.trim_end()); line.clear(); } else { line.push(c as char); }
    }
}

/// Year, month and day of a day since 1970.
fn date(days: u64) -> (u64, u64, u64) {
    // Counted from 1 March of year 0, so that the leap day is a year's last.
    let z = days + 719_468;
    let (era, of_era) = (z / 146_097, z % 146_097);
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146_096) / 365;
    let day = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    (year + era * 400 + (month <= 2) as u64, month, day - (153 * m + 2) / 5 + 1)
}

impl Device for Legacy {
    fn read(&self, region: u8, offset: u64, size: u8) -> u64 {
        let is = |p: Port| region == p as u8;
        if is(Port::Power) {
            let s = self.state.lock().unwrap();
            let mut r = [0u8; 0x80];
            r[0..2].copy_from_slice(&s.pm1_status.to_le_bytes());
            r[2..4].copy_from_slice(&s.pm1_enable.to_le_bytes());
            r[4..6].copy_from_slice(&s.pm1_control.to_le_bytes());
            r[8..12].copy_from_slice(&(self.pm_timer.now() as u32 & 0xff_ffff).to_le_bytes());
            r[0x28..0x2c].copy_from_slice(&self.gpe.load(Relaxed).to_le_bytes());
            get(&r, offset, size)
        } else if is(Port::Smc) { self.smc.read(offset) as u64
        } else if is(Port::Cmos) { if offset & 1 == 0 { 0xff } else { let index = self.state.lock().unwrap().cmos; self.cmos(index) as u64 }
        } else if is(Port::Pic1) || is(Port::Pic2) { if offset == 1 { self.state.lock().unwrap().pic[is(Port::Pic2) as usize] as u64 } else { 0 }
        } else if is(Port::Pit) { self.pit.lock().unwrap().read(offset as usize) as u64
        } else if is(Port::Speaker) {
            let pit = self.pit.lock().unwrap();
            let now = pit.counter.now();
            (self.state.lock().unwrap().port_61 & 3) as u64 | (now / 18 & 1) << 4 | (pit.channels[2].output(now) as u64) << 5
        } else if is(Port::Debug) { 0xe9
        } else if is(Port::Serial) { match offset { 0 => 0, 2 => 1, 5 => 0x60, 6 => 0xb0, _ => self.state.lock().unwrap().serial[offset as usize] as u64 }
        } else if is(Port::Other) { self.scratch.load(Relaxed) } else { 0 }
    }

    fn write(&self, region: u8, offset: u64, size: u8, value: u64) {
        let is = |p: Port| region == p as u8;
        let end = |end: End| if let Some(m) = self.machine.upgrade() { m.stop.set(end); };
        if is(Port::Power) {
            let mut s = self.state.lock().unwrap();
            let v = value as u16;
            match (offset, size) {
                (0, 4) => { s.pm1_status &= !v; s.pm1_enable = (value >> 16) as u16; }
                (0, _) => s.pm1_status &= !v,
                (1, 1) => s.pm1_status &= !(v << 8),
                (2, 1) => s.pm1_enable = s.pm1_enable & 0xff00 | v,
                (2, _) => s.pm1_enable = v,
                (3, 1) => s.pm1_enable = s.pm1_enable & 0xff | v << 8,
                (4, 1) => {}
                (4, _) => {
                    s.pm1_control = v & !(1 << 13) | ACPI_ON;
                    if v & 1 << 13 != 0 && v >> 10 & 7 == OFF as u16 { end(End::Off); }
                }
                (0x28, 4) => self.gpe.store(value as u32, Relaxed),
                _ => {}
            }
            self.tell(&s);
        } else if is(Port::Smc) { self.smc.write(offset, value as u8);
        } else if is(Port::Cmos) { if offset & 1 == 0 { self.state.lock().unwrap().cmos = value as u8 & 0x7f; }   // the clock always has this PC's time
        } else if is(Port::Pic1) || is(Port::Pic2) { if offset == 1 { self.state.lock().unwrap().pic[is(Port::Pic2) as usize] = value as u8; }
        } else if is(Port::Pit) { self.pit.lock().unwrap().write(offset as usize, value as u8);
        } else if is(Port::Speaker) {
            let mut pit = self.pit.lock().unwrap();
            let mut s = self.state.lock().unwrap();
            if value & 1 != 0 && s.port_61 & 1 == 0 { pit.channels[2].start = pit.counter.now(); }
            s.port_61 = value as u8;
        } else if is(Port::Reset) { if value & 4 != 0 { end(End::Reset); }
        } else if is(Port::Debug) { self.debug(value as u8);
        } else if is(Port::Serial) { 
            let mut s = self.state.lock().unwrap();
            s.serial[offset as usize] = value as u8;
            let speed = s.serial[3] & 0x80 != 0;   // port 0 then takes the line's speed
            drop(s);
            if offset == 0 && !speed { self.debug(value as u8); }
       
        } else if is(Port::Other) { self.scratch.store(value, Relaxed); }
    }
}

impl PitChannel {
    fn count(&self, now: u64) -> u16 {
        let (reload, gone) = (if self.reload == 0 { 0x10000 } else { self.reload as u64 }, now - self.start);
        match self.mode { 2 => (reload - gone % reload) as u16, 3 => (reload - gone * 2 % reload) as u16, _ => (reload as i64 - gone as i64) as u16 }
    }
    fn output(&self, now: u64) -> bool {
        let (reload, gone) = (if self.reload == 0 { 0x10000 } else { self.reload as u64 }, now - self.start);
        match self.mode { 2 => true, 3 => gone % reload < reload / 2, _ => gone >= reload }
    }
}
impl Pit {
    fn read(&mut self, i: usize) -> u8 {
        let now = self.counter.now();
        let Some(c) = self.channels.get_mut(i) else { return 0xff };
        let v = c.latch.unwrap_or_else(|| c.count(now));
        match c.access {
            1 => { c.latch = None; v as u8 }
            2 => { c.latch = None; (v >> 8) as u8 }
            _ => { c.high = !c.high; if c.high { v as u8 } else { c.latch = None; (v >> 8) as u8 } }
        }
    }
    fn write(&mut self, i: usize, value: u8) {
        let now = self.counter.now();
        if i == 3 {
            let Some(c) = self.channels.get_mut((value >> 6) as usize) else { return };
            if value >> 4 & 3 == 0 { if c.latch.is_none() { c.latch = Some(c.count(now)); } return; }
            *c = PitChannel { mode: match value >> 1 & 7 { 6 => 2, 7 => 3, m => m }, access: value >> 4 & 3, start: now, ..Default::default() };
            return;
        }
        let c = &mut self.channels[i];
        match c.access {
            1 => { c.reload = value as u32; c.start = now; }
            2 => { c.reload = (value as u32) << 8; c.start = now; }
            _ if !c.high => { c.low = value; c.high = true; }
            _ => { c.reload = (value as u32) << 8 | c.low as u32; c.high = false; c.start = now; }
        }
    }
}

/// Apple's system management controller, as far as macOS insists on it: a few keys, read through three ports.
struct Smc { keys: Vec<([u8; 4], Vec<u8>)>, state: Mutex<SmcState> }
#[derive(Default)]
struct SmcState { command: u8, asked: Vec<u8>, answer: std::collections::VecDeque<u8>, status: u8, error: u8 }

const SMC_READ: u8 = 0x10;
/// The name of the key with this number. macOS goes through all of them, and tries for ever if it isn't told where they end.
const SMC_NAME: u8 = 0x12;
const SMC_BUSY: u8 = 4;
const SMC_HAS_DATA: u8 = 1;
const SMC_ACCEPTS: u8 = 8;

impl Smc {
    fn new(key: &str) -> Smc {
        let half = key.len().min(32);
        let keys = vec![(*b"OSK0", key.as_bytes()[..half].to_vec()), (*b"OSK1", key.as_bytes()[half..].to_vec()), (*b"REV ", vec![1, 0x13, 0x0f, 0, 0, 3]), (*b"NATJ", vec![0]), (*b"MSSP", vec![0]), (*b"MSSD", vec![3])];
        Smc { keys, state: Mutex::default() }
    }

    fn read(&self, port: u64) -> u8 {
        let mut s = self.state.lock().unwrap();
        match port {
            0 => { let b = s.answer.pop_front().unwrap_or(0); if s.answer.is_empty() { s.status = 0; } b }
            4 => s.status,
            0x1e => std::mem::take(&mut s.error),
            _ => 0,
        }
    }

    fn write(&self, port: u64, value: u8) {
        let mut s = self.state.lock().unwrap();
        match port {
            4 => {
                let known = matches!(value, SMC_READ | SMC_NAME);
                *s = SmcState { command: value, status: if known { SMC_BUSY | SMC_ACCEPTS } else { 0 }, error: if known { 0 } else { 0x82 }, ..Default::default() };
            }
            0 if s.status & SMC_ACCEPTS != 0 => {
                s.asked.push(value);
                s.status = SMC_BUSY | SMC_ACCEPTS;
                let name = s.command == SMC_NAME;
                if s.asked.len() < 4 + !name as usize { return; }
                // The key's number, or its name and how many bytes to read.
                let (what, number) = (&s.asked[..4], u32::from_be_bytes(s.asked[..4].try_into().unwrap()));
                let found = if name { self.keys.get(number as usize).map(|k| &k.0[..]) } else { self.keys.iter().find(|k| k.0 == what).map(|k| &k.1[..]) };
                match found {
                    Some(found) => { s.answer = found.iter().copied().chain(std::iter::repeat(0)).take(if name { 4 } else { value as usize }).collect(); s.status = SMC_BUSY | SMC_HAS_DATA; }
                    None => { s.status = 0; s.error = if name { 0xb8 } else { 0x84 }; }
                }
                s.asked.clear();
            }
            _ => {}
        }
    }
}

/// A part of the chipset that only has to keep what is written to it.
pub struct Scratch(Mutex<Vec<u8>>);
impl Scratch { pub fn new(size: usize) -> Arc<Scratch> { Arc::new(Scratch(Mutex::new(vec![0; size]))) } }
impl Device for Scratch {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 { get(&self.0.lock().unwrap(), offset, size) }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) { put(&mut self.0.lock().unwrap(), offset, size, value); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_date() {
        assert_eq!((date(0), date(59), date(11016), date(20816)), ((1970, 1, 1), (1970, 3, 1), (2000, 2, 29), (2026, 12, 29)));
    }

    #[test]
    fn the_smc_answers_its_keys() {
        let smc = Smc::new(&("a".repeat(32) + &"b".repeat(32)));
        let command = |command: u8, key: &[u8; 4], n: u8| {   // an index has no length after it
            smc.write(4, command);
            for b in key { assert_eq!(smc.read(4), 12); smc.write(0, *b); }
            if command == SMC_READ { smc.write(0, n); }
            (0..n).map_while(|_| (smc.read(4) == 5).then(|| smc.read(0))).collect::<Vec<_>>()
        };
        let ask = |key, n| command(SMC_READ, key, n);
        assert_eq!(ask(b"OSK1", 32), [b'b'; 32]);
        assert_eq!((smc.read(4), smc.read(0x1e)), (0, 0));
        assert_eq!((ask(b"XXXX", 1), smc.read(0x1e)), (vec![], 0x84));
        assert_eq!((command(SMC_NAME, &[0, 0, 0, 1], 4), command(SMC_NAME, &[0, 0, 0, 99], 4), smc.read(0x1e)), (b"OSK1".to_vec(), vec![], 0xb8));
    }

    #[test]
    fn the_old_timer_counts_down() {
        let mut pit = Pit { counter: Counter::new(1_193_182), channels: Default::default() };
        pit.write(3, 0xb0);
        pit.write(2, 0xff);
        pit.write(2, 0xff);
        std::thread::sleep(std::time::Duration::from_millis(5));
        pit.write(3, 0x80);
        let count = pit.read(2) as u32 | (pit.read(2) as u32) << 8;
        assert!((30_000..60_000).contains(&count), "{count}");
        assert!(!pit.channels[2].output(pit.counter.now()));
    }
}
