//! The Mac's USB controller (xHCI) with its keyboard and pointer, and ports for other devices (passed.rs, stick.rs).
use crate::bus::{get, put, Device};
use crate::clock::Counter;
use crate::hv::Machine;
use crate::mem::Ram;
use crate::pci::{About, Bar, Function, Msix, MSIX_BAR};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};

// Where each group of registers is in the BAR.
const OPERATIONAL: u64 = 0x40;
const PORT_REGISTERS: u64 = 0x440;
const PROTOCOLS: u64 = 0x800;
const RUNTIME: u64 = 0x1000;
const INTERRUPTER: u64 = RUNTIME + 0x20;
const INTERRUPTERS_END: u64 = INTERRUPTER + INTERRUPTERS as u64 * 32;
const DOORBELLS: u64 = 0x2000;

const SLOTS: usize = 16;
/// Those for USB 2, then as many for USB 3.
const PORTS: usize = 14;
const USB3: usize = PORTS / 2;
const PORTS_END: u64 = PORT_REGISTERS + PORTS as u64 * 16;
/// How many transfers of an endpoint a device has at a time, and the longest one.
const AHEAD: usize = 16;
const LONGEST: usize = 16 << 20;

// How a transfer or a command ended.
const SUCCESS: u32 = 1;
const TRANSACTION_ERROR: u32 = 4;
const TRB_ERROR: u32 = 5;
const STALL: u32 = 6;
const NO_SLOTS: u32 = 9;
const SLOT_OFF: u32 = 11;
const SHORT: u32 = 13;
const RING_STOPPED: u32 = 24;
const STOPPED: u32 = 26;

// Bits of a port's state.
const CONNECTED: u32 = 1;
const ENABLED: u32 = 1 << 1;
const RESET: u32 = 1 << 4;
const POWER: u32 = 1 << 9;
const CONNECT_CHANGED: u32 = 1 << 17;
const RESET_CHANGED: u32 = 1 << 21;
const LINK_CHANGED: u32 = 1 << 22;
const CHANGES: u32 = 0x7f << 17;
const WARM_RESET_CHANGED: u32 = 1 << 19;
const WARM_RESET: u32 = 1 << 31;
const SPEED: u32 = 15 << 10;
const HIGH_SPEED: u32 = 3 << 10;
const LINK: u32 = 15 << 5;
const POLLING: u32 = 7 << 5;
const SUSPENDED: u32 = 3 << 5;
const RESUMING: u32 = 15 << 5;

/// One entry of a ring: a parameter, a length and flags with the kind.
#[derive(Clone, Copy)]
struct Trb { at: u64, parameter: u64, status: u32, control: u32 }
impl Trb {
    fn kind(self) -> u32 { self.control >> 10 & 63 }
    fn interrupter(self) -> usize { self.status as usize >> 22 }
    fn has(self, flag: u32) -> bool { self.control & flag != 0 }
}
const SHORT_COUNTS: u32 = 1 << 2;
const CHAIN: u32 = 1 << 4;
const INTERRUPT: u32 = 1 << 5;
const IMMEDIATE: u32 = 1 << 6;
const EVENT_DATA: u32 = 7;

#[derive(Clone, Copy, Default)]
struct Ring { at: u64, cycle: bool }

impl Ring {
    fn new(pointer: u64) -> Ring { Ring { at: pointer & !15, cycle: pointer & 1 != 0 } }
    fn pointer(self) -> u64 { self.at | self.cycle as u64 }

    /// The entry here, past links. None: there is no new one.
    fn next(&mut self, ram: &Ram) -> Option<Trb> {
        for _ in 0..32 {
            let b: [u8; 16] = ram.bytes(self.at);
            let t = Trb { at: self.at, parameter: get(&b, 0, 8), status: get(&b, 8, 4) as u32, control: get(&b, 12, 4) as u32 };
            if t.has(1) != self.cycle { return None; }
            if t.kind() != 6 { self.at += 16; return Some(t); }
            self.at = t.parameter & !15;
            self.cycle ^= t.has(2);
        }
        None
    }

    /// All entries that belong together. None: they aren't all there yet.
    fn transfer(&mut self, ram: &Ram) -> Option<Vec<Trb>> {
        let mut r = *self;
        let mut all = Vec::new();
        loop {
            let t = r.next(ram)?;
            all.push(t);
            if !t.has(CHAIN) || all.len() > 4096 { *self = r; return Some(all); }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum State { #[default] Off, Running, Halted, Stopped }

#[derive(Clone, Copy, Default)]
struct Endpoint { ring: Ring, state: State, kind: u8 }

struct Slot {
    port: usize, context: u64, endpoints: [Endpoint; 32], setup: [u8; 8], answer: Option<Vec<u8>>,
    /// What is on its port, if that isn't the keyboard or pointer; the request it is busy with, and its transfers.
    host: Option<Arc<dyn Host>>, asked: Option<u64>, waiting: [VecDeque<Waiting>; 32],
}

/// A transfer that a device has. `ring`: where it starts.
struct Waiting { token: u64, ring: Ring, transfer: Vec<Trb>, end: Option<(End, Vec<u8>)> }

/// How a device ended what it was asked for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum End { Done, Stalled, Failed, Cancelled, Gone }

/// An endpoint's address in USB, from its number in the controller. The control endpoint is 0.
fn address(endpoint: usize) -> u8 { if endpoint == 1 { 0 } else { (endpoint / 2) as u8 | (endpoint as u8 & 1) << 7 } }

/// A device on one of the ports. It answers later, from a thread of its own, with Usb::done and the same token.
pub trait Host: Send + Sync {
    /// In USB's numbers: 1 full, 2 low, 3 high, 4 super.
    fn speed(&self) -> u32;
    /// Data for the device, or as many bytes to fill from it. `address`: the endpoint's, with 0x80 for "from the device".
    fn transfer(&self, token: u64, address: u8, interrupt: bool, data: Vec<u8>);
    fn cancel(&self, token: u64, address: u8);
    /// A request on the control endpoint, with its data for the device.
    fn request(&self, token: u64, setup: [u8; 8], data: Vec<u8>);
    fn reset(&self);
}

/// A ring of events and its interrupt.
struct Interrupter {
    on: bool, waiting: bool, busy: bool, moderation: u32, segments: u32, segment_table: u64, dequeue: u64,
    segment: u32, index: u32, cycle: bool, events: VecDeque<(u64, u32, u32)>,
}
/// macOS uses the first three.
const INTERRUPTERS: usize = 8;

struct Registers {
    command: u32, status: u32, notify: u32, table: u64, config: u32,
    commands: Ring, commands_run: bool,
    ports: [u32; PORTS],
    interrupters: [Interrupter; INTERRUPTERS],
    slots: [Option<Slot>; SLOTS],
    devices: [Hid; 2],
    /// What else is plugged in, each with a number of its own.
    plugged: [Option<(u64, Arc<dyn Host>)>; PORTS],
    /// The command that waits until a device has given an endpoint's transfers back: its place, slot and endpoint.
    stopping: Option<(u64, usize, usize)>,
}

pub struct Usb { machine: Weak<Machine>, msix: Arc<Msix>, frames: Counter, state: Mutex<Registers> }

const RUN: u32 = 1;
const HALTED: u32 = 1;

/// A number that finds an endpoint again. Each is used once, as answers can come after the Mac has restarted.
fn token(slot: usize, endpoint: usize) -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    (LAST.fetch_add(1, Relaxed) + 1) << 16 | (slot as u64) << 8 | endpoint as u64
}

/// A port with a device: USB 3 needs no reset to be ready.
fn connected(port: usize, speed: u32) -> u32 { POWER | CONNECTED | CONNECT_CHANGED | speed << 10 | if port >= USB3 { ENABLED } else { POLLING } }

impl Registers {
    fn new(plugged: [Option<(u64, Arc<dyn Host>)>; PORTS]) -> Registers {
        let mut ports = [POWER | 5 << 5; PORTS];
        ports[..2].fill(POWER | CONNECTED | CONNECT_CHANGED | HIGH_SPEED | POLLING);
        for (i, p) in plugged.iter().enumerate() { if let Some((_, h)) = p { ports[i] = connected(i, h.speed()); } }
        Registers {
            command: 0, status: HALTED, notify: 0, table: 0, config: 0, commands: Ring::default(), commands_run: false, ports,
            interrupters: [const { Interrupter { on: false, waiting: false, busy: false, moderation: 4000, segments: 0, segment_table: 0, dequeue: 0, segment: 0, index: 0, cycle: true, events: VecDeque::new() } }; INTERRUPTERS],
            slots: [const { None }; SLOTS], devices: [Hid::keyboard(), Hid::pointer()], plugged, stopping: None,
        }
    }
    fn running(&self) -> bool { self.command & RUN != 0 }
}

impl Usb {
    pub fn new(machine: &Arc<Machine>) -> (Arc<Usb>, Arc<Function>) {
        let msix = Msix::new(machine, INTERRUPTERS);
        let usb = Arc::new(Usb { machine: Arc::downgrade(machine), msix: msix.clone(), frames: Counter::new(8000), state: Mutex::new(Registers::new([const { None }; PORTS])) });
        let about = About { vendor: 0x1b36, device: 0x000d, subsystem: (0x1af4, 0x1100), class: 0x0c0330, revision: 1 };
        // Function::new fills in the pointer to capabilities; 0x60 is the version: USB 3.
        let f = Function::new(machine, about, [Some(Bar::Mem64(0x4000)), None, Some(Bar::Mem(MSIX_BAR)), None, None, None], Some(usb.clone()), Some((2, msix)), &[]).with(0x60, &[0x30], &[]);
        (usb, f)
    }

    /// Input for the Mac, from one command: each device tells it once.
    pub fn input(&self, events: &[Input]) {
        let Some(m) = self.machine.upgrade() else { return };
        let mut s = self.state.lock().unwrap();
        for i in 0..2 {
            for e in events { s.devices[i].take(*e); }
            if !s.devices[i].report() { continue; }
            if s.ports[i] & LINK == SUSPENDED && s.devices[i].may_wake {
                s.ports[i] = s.ports[i] & !LINK | RESUMING;
                self.port_changed(&m.ram, &mut s, i, LINK_CHANGED);
            }
            for slot in 1..=SLOTS { if s.slots[slot - 1].as_ref().is_some_and(|x| x.port == i) { self.interrupt_in(&m.ram, &mut s, slot); } }
        }
    }

    /// Plugs a device in. Gives a number for it. None: no port is free.
    pub fn plug(&self, host: Arc<dyn Host>) -> Option<u64> {
        let m = self.machine.upgrade()?;
        self.plug_in(&m.ram, &mut self.state.lock().unwrap(), host)
    }
    fn plug_in(&self, ram: &Ram, s: &mut Registers, host: Arc<dyn Host>) -> Option<u64> {
        let ports = if host.speed() >= 4 { USB3..PORTS } else { s.devices.len()..USB3 };
        let port = ports.into_iter().find(|&p| s.plugged[p].is_none())?;
        let number = token(0, port);
        s.ports[port] = connected(port, host.speed());
        s.plugged[port] = Some((number, host));
        self.port_changed(ram, s, port, CONNECT_CHANGED);
        Some(number)
    }

    /// Whether the device is still there.
    pub fn has(&self, number: u64) -> bool { self.state.lock().unwrap().plugged.iter().flatten().any(|p| p.0 == number) }

    pub fn unplug(&self, number: u64) {
        let Some(m) = self.machine.upgrade() else { return };
        let mut s = self.state.lock().unwrap();
        if let Some(port) = s.plugged.iter().position(|p| p.as_ref().is_some_and(|p| p.0 == number)) { self.unplug_port(&m.ram, &mut s, port); }
    }
    fn unplug_port(&self, ram: &Ram, s: &mut Registers, port: usize) {
        s.plugged[port] = None;
        for x in s.slots.iter_mut().flatten().filter(|x| x.port == port) { for i in 1..32 { x.forget(i); } x.host = None; }
        s.ports[port] = s.ports[port] & !(CONNECTED | ENABLED | LINK | SPEED) | 5 << 5;
        self.port_changed(ram, s, port, CONNECT_CHANGED);
        self.stopped(ram, s);
    }

    /// A device's answer. `data`: what came from it.
    pub fn done(&self, token: u64, end: End, data: Vec<u8>) {
        let Some(m) = self.machine.upgrade() else { return };
        self.take_answer(&m.ram, &mut self.state.lock().unwrap(), token, end, data);
    }
    fn take_answer(&self, ram: &Ram, s: &mut Registers, token: u64, end: End, data: Vec<u8>) {
        let (slot, endpoint) = ((token >> 8 & 0xff) as usize, (token & 0xff) as usize);
        // The Mac may have given up on it meanwhile.
        let Some(x) = slot.checked_sub(1).and_then(|i| s.slots.get_mut(i)).and_then(|x| x.as_mut()) else { return };
        let port = x.port;
        if endpoint == 1 {
            if x.asked != Some(token) { return; }
            x.asked = None;
            x.answer = (end == End::Done).then_some(data);
            self.control(ram, s, slot);
        } else {
            let Some(w) = x.waiting[endpoint].iter_mut().find(|w| w.token == token) else { return };
            w.end = Some((end, data));
            self.settle(ram, s, slot, endpoint);
        }
        if end == End::Gone { self.unplug_port(ram, s, port); }
    }

    /// Tells the Mac about the transfers that are over, in their order.
    fn settle(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize) {
        while let Some(x) = &mut s.slots[slot - 1] {
            if x.waiting[endpoint].front().is_none_or(|w| w.end.is_none()) { break; }
            let w = x.waiting[endpoint].pop_front().unwrap();
            let (end, data) = w.end.unwrap();
            match end {
                End::Done if endpoint & 1 == 0 => self.finish_out(ram, s, slot, endpoint, &w.transfer),
                End::Done => self.finish(ram, s, slot, endpoint, &w.transfer, &data),
                End::Cancelled => {
                    // The Mac may go on with it later.
                    // shortcut: what came before the end is asked for again, matters if macOS ever resumes a half-done transfer
                    x.endpoints[endpoint].ring = w.ring;
                    x.waiting[endpoint].clear();
                }
                _ => {
                    x.forget(endpoint);
                    x.set(ram, endpoint, State::Halted);
                    let (first, code) = (w.transfer[0], if end == End::Stalled { STALL } else { TRANSACTION_ERROR });
                    self.event(ram, s, first.interrupter(), first.at, code << 24 | first.status & 0x1_ffff, (slot as u32) << 24 | (endpoint as u32) << 16 | 32 << 10);
                }
            }
        }
        self.stopped(ram, s);
        self.fill(ram, s, slot, endpoint);
    }

    /// Ends the command that waited for an endpoint, once nothing of it is left at the device.
    fn stopped(&self, ram: &Ram, s: &mut Registers) {
        let Some((at, slot, endpoint)) = s.stopping else { return };
        if s.slots[slot - 1].as_ref().is_some_and(|x| !x.waiting[endpoint].is_empty()) { return; }
        s.stopping = None;
        self.stop(ram, s, slot, endpoint);
        self.event(ram, s, 0, at, SUCCESS << 24, (slot as u32) << 24 | 33 << 10);
        self.run_commands(ram, s);
    }

    fn stop(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize) {
        let Some(x) = &mut s.slots[slot - 1] else { return };
        let Endpoint { mut ring, state, .. } = x.endpoints[endpoint];
        if endpoint == 1 { x.forget(1); }
        if state != State::Off && state != State::Halted { x.set(ram, endpoint, State::Stopped); }
        if state != State::Running { return; }
        // A transfer that waits ends as "stopped", with nothing transferred.
        if let Some(first) = ring.next(ram) { self.event(ram, s, first.interrupter(), first.at, STOPPED << 24 | first.status & 0x1_ffff, (slot as u32) << 24 | (endpoint as u32) << 16 | 32 << 10); }
    }

    /// Gives a device the transfers that the Mac has prepared.
    fn fill(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize) {
        if s.stopping.is_some_and(|(_, x, e)| (x, e) == (slot, endpoint)) { return; }
        loop {
            let token = token(slot, endpoint);
            let Some(x) = &mut s.slots[slot - 1] else { return };
            let Some(host) = x.host.clone() else { return };
            // Bulk and interrupt, each in both directions.
            // shortcut: no isochronous transfers, needed for a headset on a Bluetooth adapter or for a camera
            let kind = x.endpoints[endpoint].kind;
            if x.endpoints[endpoint].state != State::Running || !matches!(kind, 2 | 3 | 6 | 7) || x.waiting[endpoint].len() >= AHEAD { return; }
            let ring = x.endpoints[endpoint].ring;
            let Some(transfer) = x.endpoints[endpoint].ring.transfer(ram) else { return };
            let len = length(&transfer);
            let mut w = Waiting { token, ring, transfer, end: None };
            if len > LONGEST { w.end = Some((End::Failed, Vec::new())); x.waiting[endpoint].push_back(w); return self.settle(ram, s, slot, endpoint); }
            let data = if endpoint & 1 == 0 { gather(ram, &w.transfer) } else { vec![0; len] };
            x.waiting[endpoint].push_back(w);
            host.transfer(token, address(endpoint), kind & 3 == 3, data);
        }
    }

    /// Puts an event into one of the Mac's rings.
    fn event(&self, ram: &Ram, s: &mut Registers, ring: usize, parameter: u64, status: u32, control: u32) {
        let ring = ring % INTERRUPTERS;
        s.interrupters[ring].events.push_back((parameter, status, control));
        self.send_events(ram, s, ring);
    }

    fn send_events(&self, ram: &Ram, s: &mut Registers, ring: usize) {
        let i = &mut s.interrupters[ring];
        if i.segments == 0 || s.command & RUN == 0 { return; }
        let table = i.segment_table;
        let segment = |n: u32| { let b: [u8; 16] = ram.bytes(table + n as u64 * 16); (get(&b, 0, 8) & !63, (get(&b, 8, 4) as u32).clamp(1, 4096)) };
        let (mut at, mut size) = segment(i.segment);
        let mut any = false;
        while let Some(&(parameter, status, control)) = i.events.front() {
            // One entry stays free: a full ring would look like an empty one.
            let (mut index, mut next, mut cycle) = (i.index + 1, i.segment, i.cycle);
            if index >= size { (index, next) = (0, next + 1); if next >= i.segments { (next, cycle) = (0, !cycle); } }
            let after = segment(next);
            if after.0 + index as u64 * 16 == i.dequeue & !15 { break; }
            let place = at + i.index as u64 * 16;
            ram.write(place, &[&parameter.to_le_bytes()[..], &status.to_le_bytes()].concat());
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            ram.write(place + 12, &(control | i.cycle as u32).to_le_bytes());
            i.events.pop_front();
            (i.index, i.segment, i.cycle, at, size, any) = (index, next, cycle, after.0, after.1, true);
        }
        if any { self.interrupt(s, ring); }
    }

    fn interrupt(&self, s: &mut Registers, ring: usize) {
        s.status |= 1 << 3;
        let i = &mut s.interrupters[ring];
        if i.busy { return; }
        (i.busy, i.waiting) = (true, true);
        self.fire(s, ring);
    }
    fn fire(&self, s: &mut Registers, ring: usize) {
        let i = &mut s.interrupters[ring];
        if i.waiting && i.on && s.command & 4 != 0 { i.waiting = false; self.msix.fire(ring as u16); }
    }

    fn port_changed(&self, ram: &Ram, s: &mut Registers, port: usize, change: u32) {
        s.ports[port] |= change;
        s.status |= 1 << 4;
        if s.running() { self.event(ram, s, 0, (port as u64 + 1) << 24, SUCCESS << 24, 34 << 10); }
    }

    fn port(&self, ram: &Ram, s: &mut Registers, i: usize, value: u32) {
        s.ports[i] &= !(value & CHANGES);
        let connected = s.ports[i] & CONNECTED != 0;
        if value & POWER == 0 { s.ports[i] &= !POWER; } else { s.ports[i] |= POWER; }
        if value & ENABLED != 0 { s.ports[i] &= !ENABLED; }
        let warm = i >= USB3 && value & WARM_RESET != 0;
        if (value & RESET != 0 || warm) && connected {
            s.ports[i] = s.ports[i] & !LINK | ENABLED;
            if let Some(d) = s.devices.get_mut(i) { d.reset(); }
            if let Some((_, h)) = &s.plugged[i] { h.reset(); }
            self.port_changed(ram, s, i, RESET_CHANGED | if warm { WARM_RESET_CHANGED } else { 0 });
        } else if value & 1 << 16 != 0 && connected {
            let before = s.ports[i] & LINK;
            match value & LINK {
                0 => { s.ports[i] &= !LINK; if before == SUSPENDED || before == RESUMING { self.port_changed(ram, s, i, LINK_CHANGED); } }
                link @ (SUSPENDED | RESUMING) => s.ports[i] = s.ports[i] & !LINK | link,
                _ => {}
            }
        }
    }

    fn run_commands(&self, ram: &Ram, s: &mut Registers) {
        if !s.running() { return; }
        s.commands_run = true;
        while s.stopping.is_none() {
            let Some(t) = s.commands.next(ram) else { return };
            let mut slot = (t.control >> 24) as usize;
            let code = match t.kind() {
                9 => match s.slots.iter().position(|s| s.is_none()) {
                    Some(free) if free < (s.config & 0xff) as usize => { s.slots[free] = Some(Slot { port: usize::MAX, context: 0, endpoints: Default::default(), setup: [0; 8], answer: None, host: None, asked: None, waiting: Default::default() }); slot = free + 1; SUCCESS }
                    _ => NO_SLOTS,
                },
                23 => SUCCESS,
                kind @ 10..=17 => if (1..=SLOTS).contains(&slot) && s.slots[slot - 1].is_some() { self.slot_command(ram, s, slot, kind, t) } else { SLOT_OFF },
                _ => TRB_ERROR,
            };
            if s.stopping.is_some() { return; }   // the answer comes later
            self.event(ram, s, 0, t.at, code << 24, (slot as u32) << 24 | 33 << 10);
        }
    }

    fn slot_command(&self, ram: &Ram, s: &mut Registers, number: usize, kind: u32, t: Trb) -> u32 {
        let table = s.table;
        let input = t.parameter & !15;
        let endpoint = (t.control >> 16 & 31) as usize;
        if kind == 15 {
            let x = s.slots[number - 1].as_ref().unwrap();
            if x.waiting[endpoint].is_empty() { self.stop(ram, s, number, endpoint); return SUCCESS; }
            s.stopping = Some((t.at, number, endpoint));
            // The last one first: none may get data that belongs to one before it.
            if let Some(h) = &x.host { for w in x.waiting[endpoint].iter().rev() { h.cancel(w.token, address(endpoint)); } }
            return SUCCESS;
        }
        let mut x = s.slots[number - 1].take().unwrap();
        let copy = |from: u64, to: u64| { let b: [u8; 32] = ram.bytes(from); ram.write(to, &b); };
        let slot_state = |x: &Slot, state: u32, address: u32| { ram.write(x.context + 12, &(state << 27 | address).to_le_bytes()); };
        let code = match kind {
            10 => { for i in 1..32 { x.forget(i); } slot_state(&x, 0, 0); return SUCCESS; }   // the slot stays empty
            11 => {
                x.context = ram.u64(table + number as u64 * 8) & !63;
                let port = (ram.u32(input + 0x20 + 4) >> 16 & 0xff) as usize;
                if port == 0 || port > PORTS || s.ports[port - 1] & CONNECTED == 0 || x.context == 0 { TRB_ERROR } else {
                    x.port = port - 1;
                    x.host = s.plugged[port - 1].as_ref().map(|p| p.1.clone());
                    copy(input + 0x20, x.context);
                    copy(input + 0x40, x.context + 0x20);
                    let only_prepare = t.has(1 << 9);
                    slot_state(&x, if only_prepare { 1 } else { 2 }, if only_prepare { 0 } else { number as u32 });
                    x.start(ram, 1);
                    SUCCESS
                }
            }
            12 if t.has(1 << 9) => { for i in 2..32 { x.set(ram, i, State::Off); } slot_state(&x, 2, number as u32); SUCCESS }
            12 => {
                let (drop, add) = (ram.u32(input), ram.u32(input + 4));
                for i in 2..32 {
                    if drop >> i & 1 != 0 { x.set(ram, i, State::Off); }
                    if add >> i & 1 != 0 { copy(input + 0x20 + i as u64 * 32, x.context + i as u64 * 32); x.start(ram, i); }
                }
                if add & 1 != 0 { ram.write(x.context, &ram.bytes::<4>(input + 0x20)); }
                slot_state(&x, if x.endpoints[2..].iter().any(|e| e.state != State::Off) { 3 } else { 2 }, number as u32);
                SUCCESS
            }
            13 => {
                let add = ram.u32(input + 4);
                if add & 1 != 0 { ram.write(x.context + 4, &ram.bytes::<2>(input + 0x24)); ram.write(x.context + 8, &ram.bytes::<4>(input + 0x28)); }
                if add & 2 != 0 { ram.write(x.context + 0x26, &ram.bytes::<2>(input + 0x46)); }
                SUCCESS
            }
            14 => { x.set(ram, endpoint, State::Stopped); SUCCESS }
            16 => { x.endpoints[endpoint].ring = Ring::new(t.parameter); let state = x.endpoints[endpoint].state; x.set(ram, endpoint, state); SUCCESS }
            _ => { for i in 2..32 { x.set(ram, i, State::Off); } slot_state(&x, 1, 0); SUCCESS }
        };
        s.slots[number - 1] = Some(x);
        code
    }

    fn doorbell(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize) {
        if slot == 0 { return self.run_commands(ram, s); }
        if slot > SLOTS || !s.running() { return; }
        let Some(x) = &mut s.slots[slot - 1] else { return };
        if x.endpoints[endpoint].state == State::Stopped { x.set(ram, endpoint, State::Running); }
        match endpoint { 1 => self.control(ram, s, slot), _ if x.host.is_some() => self.fill(ram, s, slot, endpoint), 3 => self.interrupt_in(ram, s, slot), _ => {} }
    }

    /// Reports of the keyboard or pointer, as far as the Mac asks for them.
    fn interrupt_in(&self, ram: &Ram, s: &mut Registers, slot: usize) {
        loop {
            let Some(x) = &mut s.slots[slot - 1] else { return };
            if x.endpoints[3].state != State::Running || x.port >= 2 || s.devices[x.port].reports.is_empty() { return; }
            let Some(transfer) = x.endpoints[3].ring.transfer(ram) else { return };
            let report = s.devices[x.port].reports.pop_front().unwrap();
            self.finish(ram, s, slot, 3, &transfer, &report);
        }
    }

    /// Requests on the control endpoint.
    fn control(&self, ram: &Ram, s: &mut Registers, slot: usize) {
        loop {
            let token = token(slot, 1);
            let Some(x) = &mut s.slots[slot - 1] else { return };
            if x.endpoints[1].state != State::Running || x.asked.is_some() { return; }
            let Some(transfer) = x.endpoints[1].ring.transfer(ram) else { return };
            let first = transfer[0];
            if first.kind() == 2 {
                x.setup = first.parameter.to_le_bytes();
                x.answer = s.devices.get_mut(x.port).and_then(|d| d.request(x.setup));
                // A device that is asked for data, or for none, can start; the others need theirs first.
                if let Some(h) = x.host.clone().filter(|_| x.setup[0] & 0x80 != 0 || x.setup[6..] == [0, 0]) { x.asked = Some(token); h.request(token, x.setup, Vec::new()); }
                self.finish(ram, s, slot, 1, &transfer, &[0; 8]);
                continue;
            }
            if let Some(h) = x.host.clone().filter(|_| first.kind() == 3 && x.setup[0] & 0x80 == 0) {
                x.asked = Some(token);
                h.request(token, x.setup, gather(ram, &transfer));
                self.finish_out(ram, s, slot, 1, &transfer);
                continue;
            }
            let Some(answer) = x.answer.clone() else {
                x.set(ram, 1, State::Halted);
                self.event(ram, s, first.interrupter(), first.at, STALL << 24 | first.status & 0x1_ffff, (slot as u32) << 24 | 1 << 16 | 32 << 10);
                return;
            };
            let from_mac = first.kind() != 3 || x.setup[0] & 0x80 == 0;
            if from_mac {   // data for the device, which needs none of it, or the end of the request
                self.finish_out(ram, s, slot, 1, &transfer);
            } else { self.finish(ram, s, slot, 1, &transfer, &answer); }
        }
    }

    /// Tells the Mac that a device has taken all of a transfer.
    fn finish_out(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize, transfer: &[Trb]) {
        self.finish(ram, s, slot, endpoint, &transfer.iter().map(|t| Trb { control: t.control | IMMEDIATE, ..*t }).collect::<Vec<_>>(), &vec![0; length(transfer)]);
    }

    /// Copies `data` into a transfer's buffers and tells the Mac about it as the entries ask.
    fn finish(&self, ram: &Ram, s: &mut Registers, slot: usize, endpoint: usize, transfer: &[Trb], data: &[u8]) {
        let about = (slot as u32) << 24 | (endpoint as u32) << 16 | 32 << 10;
        let (mut done, mut code) = (0, SUCCESS);
        for t in transfer {
            if t.kind() == EVENT_DATA {
                if t.has(INTERRUPT) { self.event(ram, s, t.interrupter(), t.parameter, code << 24 | done as u32 & 0xff_ffff, about | 4); }
                continue;
            }
            if code == SHORT { continue; }
            let len = t.status as usize & 0x1_ffff;
            let n = len.min(data.len() - done);
            // What comes with the entry itself was only read.
            if !t.has(IMMEDIATE) { ram.write(t.parameter, &data[done..done + n]); }
            done += n;
            if n < len { code = SHORT; }
            if t.has(INTERRUPT) || code == SHORT && t.has(SHORT_COUNTS) { self.event(ram, s, t.interrupter(), t.at, code << 24 | (len - n) as u32, about); }
        }
    }
}

/// How many bytes a transfer is about.
fn length(transfer: &[Trb]) -> usize { transfer.iter().filter(|t| t.kind() != EVENT_DATA).map(|t| t.status as usize & 0x1_ffff).sum() }

/// A transfer's data for the device.
fn gather(ram: &Ram, transfer: &[Trb]) -> Vec<u8> {
    let mut all = Vec::with_capacity(length(transfer));
    for t in transfer.iter().filter(|t| t.kind() != EVENT_DATA) {
        let (from, n) = (all.len(), t.status as usize & 0x1_ffff);
        all.resize(from + n, 0);
        if t.has(IMMEDIATE) { all[from..].iter_mut().zip(t.parameter.to_le_bytes()).for_each(|(to, b)| *to = b); } else { ram.read(t.parameter, &mut all[from..]); }
    }
    all
}

impl Slot {
    /// Takes back what the device has of an endpoint. Its answers come to nothing from now on.
    fn forget(&mut self, i: usize) {
        if let Some(first) = self.waiting[i].front() { self.endpoints[i].ring = first.ring; }
        let asked = if i == 1 { self.asked.take() } else { None };
        for token in self.waiting[i].drain(..).map(|w| w.token).rev().chain(asked) { if let Some(h) = &self.host { h.cancel(token, address(i)); } }
    }

    /// Turns an endpoint on, as its context in the Mac's memory says.
    fn start(&mut self, ram: &Ram, i: usize) { self.endpoints[i].kind = (ram.u32(self.context + i as u64 * 32 + 4) >> 3 & 7) as u8; self.endpoints[i].ring = Ring::new(ram.u64(self.context + i as u64 * 32 + 8)); self.set(ram, i, State::Running); }

    fn set(&mut self, ram: &Ram, i: usize, state: State) {
        if state == State::Off { self.forget(i); }
        let e = &mut self.endpoints[i];
        e.state = state;
        if self.context == 0 || i == 0 { return; }
        let at = self.context + i as u64 * 32;
        ram.write(at, &(ram.u32(at) & !7 | state as u32).to_le_bytes());
        ram.write(at + 8, &e.ring.pointer().to_le_bytes());
    }
}

impl Device for Usb {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        if size == 8 { return self.read(0, offset, 4) | self.read(0, offset + 4, 4) << 32; }
        let s = self.state.lock().unwrap();
        let half = |v: u64| if offset & 4 == 0 { v as u32 } else { (v >> 32) as u32 };
        let word = match offset & !3 {
            0x00 => 0x0100_0000 | OPERATIONAL as u32,
            0x04 => (PORTS as u32) << 24 | (INTERRUPTERS as u32) << 8 | SLOTS as u32,
            0x08 => 4 << 4,
            0x10 => (PROTOCOLS as u32 / 4) << 16 | 1,   // 64-bit addresses, small contexts
            0x14 => DOORBELLS as u32,
            0x18 => RUNTIME as u32,
            0x40 => s.command,
            0x44 => s.status,
            0x48 => 1,   // pages of 4 KB
            0x54 => s.notify,
            0x58 => (s.commands_run as u32) << 3,
            0x70 | 0x74 => half(s.table),
            0x78 => s.config,
            at @ PORT_REGISTERS..PORTS_END if at & 15 == 0 => s.ports[(at - PORT_REGISTERS) as usize / 16],
            PROTOCOLS => 2 << 24 | 4 << 8 | 2,
            0x804 | 0x814 => u32::from_le_bytes(*b"USB "),
            0x808 => (USB3 as u32) << 8 | 1,
            0x810 => 3 << 24 | 2,
            0x818 => (USB3 as u32) << 8 | (USB3 as u32 + 1),
            RUNTIME => self.frames.now() as u32 & 0x3fff,
            at @ INTERRUPTER..INTERRUPTERS_END => {
                let i = &s.interrupters[(at - INTERRUPTER) as usize / 32];
                match at & 31 { 0 => (i.on as u32) << 1 | i.waiting as u32, 4 => i.moderation, 8 => i.segments, 0x10 | 0x14 => half(i.segment_table), 0x18 | 0x1c => half(i.dequeue & !8 | (i.busy as u64) << 3), _ => 0 }
            }
            _ => 0,
        };
        (word as u64) >> ((offset & 3) * 8)
    }

    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        if size == 8 { self.write(0, offset, 4, value & 0xffff_ffff); self.write(0, offset + 4, 4, value >> 32); return; }
        let Some(m) = self.machine.upgrade() else { return };
        let ram = &m.ram;
        let mut guard = self.state.lock().unwrap();
        let s = &mut *guard;
        let v = value as u32;
        let half = |field: &mut u64| { let mut b = field.to_le_bytes(); put(&mut b, offset & 4, 4, value); *field = u64::from_le_bytes(b); };
        match offset {
            0x40 => {
                if v & 2 != 0 { for x in s.slots.iter_mut().flatten() { for i in 1..32 { x.forget(i); } } *s = Registers::new(std::mem::take(&mut s.plugged)); return; }
                s.command = v & 0xf0d;
                if v & RUN != 0 {
                    // No event for what is plugged in already: macOS looks itself, and an interrupt before it is ready would be the last.
                    s.status &= !HALTED;
                } else { s.status |= HALTED; s.commands_run = false; }
                for i in 0..INTERRUPTERS { self.fire(s, i); }
            }
            0x44 => s.status &= !(v & 0x41c),
            0x54 => s.notify = v,
            0x58 => {
                if v & 6 != 0 {
                    if s.commands_run { s.commands_run = false; let at = s.commands.at; self.event(ram, s, 0, at, RING_STOPPED << 24, 33 << 10); }
                } else if !s.commands_run { s.commands = Ring { at: s.commands.at & !0xffff_ffff | (v & !63) as u64, cycle: v & 1 != 0 }; }
            }
            0x5c => if !s.commands_run { s.commands.at = s.commands.at & 0xffff_ffff | (v as u64) << 32; },
            0x70 | 0x74 => half(&mut s.table),
            0x78 => s.config = v,
            PORT_REGISTERS..PORTS_END if offset & 15 == 0 => self.port(ram, s, (offset - PORT_REGISTERS) as usize / 16, v),
            INTERRUPTER..INTERRUPTERS_END => {
                let ring = (offset - INTERRUPTER) as usize / 32;
                let i = &mut s.interrupters[ring];
                match offset & 31 {
                    0 => { if v & 1 != 0 { i.waiting = false; } i.on = v & 2 != 0; self.fire(s, ring); }
                    4 => i.moderation = v,
                    8 => i.segments = v & 0xffff,
                    0x10 | 0x14 => { half(&mut i.segment_table); (i.segment, i.index, i.cycle) = (0, 0, true); }
                    0x18 | 0x1c => {
                        half(&mut i.dequeue);
                        i.dequeue &= !8;
                        if offset & 31 == 0x18 && s.command & RUN != 0 {
                            if v & 8 != 0 { i.busy = false; }
                            self.send_events(ram, s, ring);
                            // Events came after the last one the Mac has seen: it has to look again.
                            let i = &s.interrupters[ring];
                            let base = ram.u64(i.segment_table + i.segment as u64 * 16) & !63;
                            if !i.busy && base + i.index as u64 * 16 != i.dequeue & !15 { self.interrupt(s, ring); }
                        }
                    }
                    _ => {}
                }
            }
            DOORBELLS..=0x20ff => self.doorbell(ram, s, (offset - DOORBELLS) as usize / 4, (v & 31) as usize),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Input {
    /// A key by its USB number.
    Key(u8, bool),
    /// The pointer's place across (true) or down; the whole screen is 32767.
    Place(bool, u16),
    Button(u8, bool),
    Wheel(i8),
}

/// The keyboard or the pointer.
struct Hid {
    keyboard: bool, configured: u8, may_wake: bool,
    keys: Vec<u8>, buttons: u8, place: [u16; 2], wheel: i8,
    /// The last report made, and those the Mac hasn't taken.
    last: Vec<u8>, reports: VecDeque<Vec<u8>>,
}

const KEYBOARD: [u8; 63] = [
    0x05, 1, 0x09, 6, 0xa1, 1,                                                                  // a keyboard
    0x75, 1, 0x95, 8, 0x05, 7, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0, 0x25, 1, 0x81, 2,              // eight modifiers
    0x95, 1, 0x75, 8, 0x81, 1,                                                                  // a free byte
    0x95, 5, 0x75, 1, 0x05, 8, 0x19, 1, 0x29, 5, 0x91, 2, 0x95, 1, 0x75, 3, 0x91, 1,          // lights
    0x95, 6, 0x75, 8, 0x15, 0, 0x25, 0xff, 0x05, 7, 0x19, 0, 0x29, 0xff,                       // six keys
    0x81, 0, 0xc0,
];
const POINTER: [u8; 74] = [
    0x05, 1, 0x09, 2, 0xa1, 1, 0x09, 1, 0xa1, 0,                                                // a pointer
    0x05, 9, 0x19, 1, 0x29, 3, 0x15, 0, 0x25, 1, 0x95, 3, 0x75, 1, 0x81, 2, 0x95, 1, 0x75, 5, 0x81, 1,   // three buttons
    0x05, 1, 0x09, 0x30, 0x09, 0x31, 0x15, 0, 0x26, 0xff, 0x7f, 0x35, 0, 0x46, 0xff, 0x7f, 0x75, 16, 0x95, 2, 0x81, 2,   // its place
    0x05, 1, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0, 0x45, 0, 0x75, 8, 0x95, 1, 0x81, 6,   // the wheel
    0xc0, 0xc0,
];

impl Hid {
    fn new(keyboard: bool) -> Hid { let mut h = Hid { keyboard, configured: 0, may_wake: false, keys: Vec::new(), buttons: 0, place: [0; 2], wheel: 0, last: Vec::new(), reports: VecDeque::new() }; h.last = h.now(); h }
    fn keyboard() -> Hid { Hid::new(true) }
    fn pointer() -> Hid { Hid::new(false) }
    fn reset(&mut self) { (self.configured, self.may_wake) = (0, false); self.reports.clear(); }

    fn take(&mut self, e: Input) {
        match e {
            Input::Key(k, down) if self.keyboard => { self.keys.retain(|&x| x != k); if down { self.keys.push(k); } }
            Input::Place(across, v) if !self.keyboard => self.place[!across as usize] = v.min(0x7fff),
            Input::Button(bit, down) if !self.keyboard => self.buttons = if down { self.buttons | bit } else { self.buttons & !bit },
            Input::Wheel(n) if !self.keyboard => self.wheel = self.wheel.saturating_add(n),
            _ => {}
        }
    }

    fn now(&self) -> Vec<u8> {
        if !self.keyboard { let ([x0, x1], [y0, y1]) = (self.place[0].to_le_bytes(), self.place[1].to_le_bytes()); return vec![self.buttons, x0, x1, y0, y1, self.wheel as u8]; }
        let mut r = vec![0; 8];
        let mut plain = self.keys.iter().filter(|&&k| k < 0xe0);
        for k in self.keys.iter().filter(|&&k| k >= 0xe0) { r[0] |= 1 << (k & 7); }
        if plain.clone().count() > 6 { r[2..].fill(1); } else { for b in &mut r[2..] { *b = plain.next().copied().unwrap_or(0); } }
        r
    }

    /// Makes a report if something changed. True: there is something for the Mac.
    fn report(&mut self) -> bool {
        let now = self.now();
        let wheel = std::mem::take(&mut self.wheel);
        if now == self.last && wheel == 0 { return !self.reports.is_empty(); }
        // Of a pointer that moves faster than the Mac looks, only the last place counts.
        let moved = |a: &[u8], b: &[u8]| a[0] == b[0] && a[5] == 0 && b[5] == 0;
        if !self.keyboard && self.reports.len() > 1 && self.reports.back().is_some_and(|r| moved(r, &now)) && moved(&self.reports[self.reports.len() - 2], &now) { self.reports.pop_back(); }
        self.last = now.clone();
        if !self.keyboard { self.last[5] = 0; }
        if self.configured != 0 && self.reports.len() < 256 { self.reports.push_back(now); }
        !self.reports.is_empty()
    }

    fn hid_descriptor(&self) -> Vec<u8> { vec![9, 0x21, 0x11, 1, 0, 1, 0x22, if self.keyboard { KEYBOARD.len() } else { POINTER.len() } as u8, 0] }

    /// Answers a request, with nothing if it only had to be done. None: the device doesn't know it.
    fn request(&mut self, s: [u8; 8]) -> Option<Vec<u8>> {
        let (value, len) = (u16::from_le_bytes([s[2], s[3]]), u16::from_le_bytes([s[6], s[7]]) as usize);
        let text = |t: &str| [vec![t.len() as u8 * 2 + 2, 3], t.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        let mut answer = match (s[0], s[1]) {
            (0x80, 6) => match (s[3], s[2]) {
                // The numbers existing Macs know: with others, macOS asks what kind of keyboard this is.
                (1, _) => vec![18, 1, 0, 2, 0, 0, 0, 64, 0x27, 6, 1, 0, 0, 0, 1, 2, 0, 1],
                (2, 0) => [&[9, 2, 34, 0, 1, 1, 0, 0xa0, 50, 9, 4, 0, 0, 1, 3, self.keyboard as u8, self.keyboard as u8, 0][..], &self.hid_descriptor(), &[7, 5, 0x81, 3, 8, 0, 4]].concat(),   // asked every millisecond
                (3, 0) => vec![4, 3, 9, 4],
                (3, 1) => text("RWSM"),
                (3, 2) => text(if self.keyboard { "Keyboard" } else { "Pointer" }),
                _ => return None,
            },
            (0x81, 6) => match s[3] { 0x21 => self.hid_descriptor(), 0x22 => if self.keyboard { KEYBOARD.to_vec() } else { POINTER.to_vec() }, _ => return None },
            (0x80, 0) => vec![(self.may_wake as u8) << 1, 0],
            (0x81 | 0x82, 0) => vec![0, 0],
            (0x80, 8) => vec![self.configured],
            (0x81, 10) => vec![0],
            (0, 9) => { self.configured = s[2]; vec![] }
            (0, 1 | 3) if value == 1 => { self.may_wake = s[1] == 3; vec![] }
            (1 | 2, 1 | 3) | (1, 11) => vec![],
            (0xa1, 1) => self.last.clone(),
            (0xa1, 2) => vec![0],
            (0xa1, 3) => vec![1],
            (0x21, 9..=11) => vec![],
            _ => return None,
        };
        answer.truncate(len);
        Some(answer)
    }
}

/// The USB number of a key that RWSM names.
pub fn key(name: &str) -> Option<u8> {
    let b = name.as_bytes();
    if let [c] = b { return match c { b'a'..=b'z' => Some(4 + c - b'a'), b'1'..=b'9' => Some(0x1e + c - b'1'), b'0' => Some(0x27), _ => None }; }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) { return match n { 1..=12 => Some(0x39 + n), 13..=24 => Some(0x68 + n - 13), _ => None }; }
    if let Some(n) = name.strip_prefix("kp_").and_then(|n| n.parse::<u8>().ok()) { return match n { 0 => Some(0x62), 1..=9 => Some(0x58 + n), _ => None }; }
    const NAMES: [(&str, u8); 51] = [
        ("ret", 0x28), ("esc", 0x29), ("backspace", 0x2a), ("tab", 0x2b), ("spc", 0x2c), ("minus", 0x2d), ("equal", 0x2e), ("bracket_left", 0x2f), ("bracket_right", 0x30), ("backslash", 0x31),
        ("semicolon", 0x33), ("apostrophe", 0x34), ("grave_accent", 0x35), ("comma", 0x36), ("dot", 0x37), ("slash", 0x38), ("caps_lock", 0x39), ("print", 0x46), ("scroll_lock", 0x47), ("pause", 0x48),
        ("insert", 0x49), ("home", 0x4a), ("pgup", 0x4b), ("delete", 0x4c), ("end", 0x4d), ("pgdn", 0x4e), ("right", 0x4f), ("left", 0x50), ("down", 0x51), ("up", 0x52), ("num_lock", 0x53),
        ("kp_divide", 0x54), ("kp_multiply", 0x55), ("kp_subtract", 0x56), ("kp_add", 0x57), ("kp_enter", 0x58), ("kp_decimal", 0x63), ("less", 0x64), ("menu", 0x65), ("compose", 0x65), ("power", 0x66), ("kp_equals", 0x67),
        ("ctrl", 0xe0), ("shift", 0xe1), ("alt", 0xe2), ("meta_l", 0xe3), ("ctrl_r", 0xe4), ("shift_r", 0xe5), ("alt_r", 0xe6), ("meta_r", 0xe7), ("sysrq", 0x46),
    ];
    NAMES.iter().find(|n| n.0 == name).map(|n| n.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_every_key_rwsm_sends() {
        for vk in 0..256 { if let Some(name) = rwsm_runtime::streamer::input::qcode(vk) { assert!(key(name).is_some(), "{name}"); } }
        assert_eq!(["a", "0", "f12", "kp_3", "power", "meta_l"].map(key), [4, 0x27, 0x45, 0x5b, 0x66, 0xe3].map(Some));
    }

    /// The Mac's side: rings in its memory, one after the other from 0x2000 on (commands, then by endpoint).
    struct Driver { m: Arc<Machine>, usb: Arc<Usb>, events: u64, ends: [u64; 32] }
    impl Driver {
        fn set(&self, at: u64, v: u64) { self.usb.write(0, at, 4, v & 0xffff_ffff); if at != 0x40 && at < DOORBELLS && v >> 32 != 0 { self.usb.write(0, at + 4, 4, v >> 32); } }
        fn push(&mut self, ring: usize, bell: (u64, u64), parameter: u64, status: u32, control: u32) {
            let at = 0x2000 + ring as u64 * 0x1000 + self.ends[ring] * 16;
            self.m.ram.write(at, &[&parameter.to_le_bytes()[..], &status.to_le_bytes(), &(control | 1).to_le_bytes()].concat());
            self.ends[ring] += 1;
            if bell.0 != u64::MAX { self.set(DOORBELLS + bell.0 * 4, bell.1); }
        }
        /// The next event: its kind, how it ended, its parameter and its lengths.
        fn event(&mut self) -> (u32, u32, u64, u32, u32) {
            let at = 0x40000 + self.events * 16;
            let start = std::time::Instant::now();
            while self.m.ram.u32(at + 12) & 1 == 0 { assert!(start.elapsed().as_secs() < 5, "no event"); std::thread::yield_now(); }
            self.events += 1;
            let (status, control) = (self.m.ram.u32(at + 8), self.m.ram.u32(at + 12));
            (control >> 10 & 63, status >> 24, self.m.ram.u64(at), status & 0xff_ffff, control >> 24)
        }
        fn command(&mut self, kind: u32, parameter: u64, control: u32) -> (u32, u32) {
            self.push(0, (0, 0), parameter, 0, kind << 10 | control);
            let e = self.event();
            assert_eq!(e.0, 33);
            (e.1, e.4)
        }
        /// Data on a bulk endpoint, by its number in the controller.
        fn bulk(&mut self, endpoint: usize, buffer: u64, len: u32) { self.push(endpoint, (1, endpoint as u64), buffer, len, 1 << 10 | INTERRUPT); }
        fn control(&mut self, setup: [u8; 8]) {
            self.push(1, (u64::MAX, 0), u64::from_le_bytes(setup), 8, 2 << 10 | IMMEDIATE | 3 << 16);
            self.push(1, (u64::MAX, 0), 0x50000, u16::from_le_bytes([setup[6], setup[7]]) as u32, 3 << 10 | 1 << 16);
            self.push(1, (1, 1), 0, 0, 4 << 10 | INTERRUPT);
        }
    }

    #[test]
    fn serves_a_stick_that_comes_and_goes() {
        let folder = std::env::temp_dir().join(format!("rwsm-stick-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("rwsm-offline-setup.sh"), "hello").unwrap();
        let m = Arc::new(Machine::new(1, 64 << 20).unwrap());
        let (usb, _controller) = Usb::new(&m);
        let mut d = Driver { m: m.clone(), usb: usb.clone(), events: 0, ends: [0; 32] };
        for (at, v) in [(0x70, 0x1000), (0x58, 0x2001), (0x78, 16), (INTERRUPTER + 8, 1), (INTERRUPTER + 0x18, 0x40000), (INTERRUPTER + 0x10, 0x1800), (0x40, RUN as u64)] { d.set(at, v); }
        m.ram.write(0x1800, &[&0x40000u64.to_le_bytes()[..], &4096u64.to_le_bytes()].concat());

        let number = usb.plug(crate::stick::Stick::new(&usb, &folder, "RWSMPAYLOAD").unwrap()).unwrap();
        assert_eq!((d.event().2 >> 24, d.usb.read(0, PORT_REGISTERS + 32, 4) as u32 & (CONNECTED | SPEED)), (3, CONNECTED | HIGH_SPEED));
        d.set(PORT_REGISTERS + 32, (POWER | RESET) as u64);
        assert_eq!(d.event().0, 34);
        assert_eq!(d.command(9, 0, 0), (SUCCESS, 1));
        // Its contexts: on port 3; the control endpoint, bulk in (3) and bulk out (4).
        m.ram.write(0x1008, &0x60000u64.to_le_bytes());
        let context = |i: u64, kind: u32| { let at = 0x70020 + i * 32; m.ram.write(at + 4, &(kind << 3).to_le_bytes()); m.ram.write(at + 8, &(0x2001 + i * 0x1000).to_le_bytes()); };
        m.ram.write(0x70004, &3u32.to_le_bytes());
        m.ram.write(0x70024, &(3u32 << 16).to_le_bytes());
        context(1, 4);
        assert_eq!(d.command(11, 0x70000, 1 << 24), (SUCCESS, 1));
        context(3, 6);
        context(4, 2);
        m.ram.write(0x70004, &0b11001u32.to_le_bytes());
        assert_eq!(d.command(12, 0x70000, 1 << 24), (SUCCESS, 1));

        d.control([0x80, 6, 0, 1, 0, 0, 18, 0]);
        assert_eq!((d.event().1, m.ram.bytes::<2>(0x50000)), (SUCCESS, [18, 1]));

        // The first sector: the command, its data and its result.
        let read = [&b"USBC\x01\0\0\0"[..], &512u32.to_le_bytes(), &[0x80, 0, 10, 0x28, 0, 0, 0, 0, 0, 0, 0, 1], &[0; 7]].concat();
        m.ram.write(0x51000, &read);
        d.bulk(4, 0x51000, 31);
        assert_eq!(d.event().1, SUCCESS);
        d.bulk(3, 0x52000, 512);
        assert_eq!(d.event().1, SUCCESS);
        d.bulk(3, 0x53000, 512);
        assert_eq!((d.event(), m.ram.bytes::<2>(0x521fe)), ((32, SHORT, 0x2000 + 3 * 0x1000 + 16, 512 - 13, 1), [0x55, 0xaa]));

        // The Mac stops an endpoint that waits, and goes on with it.
        d.bulk(3, 0x54000, 512);
        d.push(0, (0, 0), 0, 0, 15 << 10 | 3 << 16 | 1 << 24);
        assert_eq!((d.event().1, d.event().0), (STOPPED, 33));
        d.bulk(4, 0x51000, 31);
        assert_eq!(d.event().1, SUCCESS);
        d.set(DOORBELLS + 4, 3);
        assert_eq!((d.event().2, m.ram.bytes::<2>(0x541fe)), (0x2000 + 3 * 0x1000 + 32, [0x55, 0xaa]));

        // A request it doesn't know stalls.
        d.control([0x80, 6, 0, 15, 0, 0, 5, 0]);
        assert_eq!(d.event().1, STALL);

        d.bulk(3, 0x55000, 512);
        assert_eq!(d.event().1, SHORT);
        d.bulk(3, 0x55000, 512);
        assert!(usb.has(number));
        usb.unplug(number);
        assert_eq!((d.event().0, usb.has(number), d.usb.read(0, PORT_REGISTERS + 32, 4) as u32 & CONNECTED), (34, false, 0));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn reports_each_change() {
        let mut k = Hid::keyboard();
        assert_eq!(k.request([0x80, 6, 0, 1, 0, 0, 8, 0]).unwrap().len(), 8);
        let config = k.request([0x80, 6, 0, 2, 0, 0, 255, 0]).unwrap();
        assert_eq!((config.len(), config[2]), (34, 34));
        k.request([0, 9, 1, 0, 0, 0, 0, 0]).unwrap();
        k.take(Input::Key(0xe3, true));
        k.take(Input::Key(4, true));
        assert!(k.report() && k.reports.pop_front().unwrap() == [8, 0, 4, 0, 0, 0, 0, 0]);
        k.take(Input::Key(4, false));
        assert!(k.report() && k.reports.pop_front().unwrap() == [8, 0, 0, 0, 0, 0, 0, 0]);
        assert!(!k.report());

        let mut p = Hid::pointer();
        p.configured = 1;
        for x in 0..100 { p.take(Input::Place(true, x)); p.report(); }
        for _ in 0..3 { p.take(Input::Wheel(1)); p.report(); }
        let reports: Vec<_> = p.reports.drain(..).collect();
        assert_eq!(reports.len(), 2 + 3);
        assert_eq!((reports[1][1], &reports[4][..]), (99, &[0, 99, 0, 0, 0, 1][..]));
    }
}
