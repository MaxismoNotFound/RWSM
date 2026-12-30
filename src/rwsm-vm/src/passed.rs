//! This PC's USB devices in the Mac's ports, taken from Windows with UsbDk.
use crate::control::Current;
use crate::usb::{End, Host, Usb};
use rwsm_runtime::vm::usbdk::{self, Fault, Held, Job, BULK, CONTROL, INTERRUPT};
use rwsm_runtime::win::Handle;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::*;

/// What the Mac has besides its keyboard and pointer, by the names RWSM gave it.
#[derive(Default)]
pub struct Devices(Mutex<HashMap<String, Sender<()>>>);

impl Devices {
    /// Plugs something in, and again whenever it is gone: an iPhone leaves and comes back while it pairs, and
    /// a Mac that restarts has new ports. `plug` gives its number there.
    pub fn add(&self, id: &str, current: &Current, plug: impl Fn(&Arc<Usb>) -> Result<u64, String> + Send + 'static) -> Result<(), String> {
        let mut all = self.0.lock().unwrap();
        if all.contains_key(id) { return Err(format!("{id} is there already")); }
        let current = current.clone();
        let usb = move || current.lock().unwrap().as_ref().map(|p| p.usb.clone()).ok_or("the VM is starting".to_string());
        let first = usb()?;
        let mut now = Some((Arc::downgrade(&first), plug(&first)?));
        let (keep, ended) = channel();
        all.insert(id.into(), keep);
        std::thread::spawn(move || loop {
            let there = now.as_ref().and_then(|(usb, number)| Some((usb.upgrade()?, *number))).filter(|(usb, number)| usb.has(*number));
            if ended.recv_timeout(Duration::from_millis(300)) == Err(RecvTimeoutError::Disconnected) { if let Some((usb, number)) = there { usb.unplug(number); } return; }
            if there.is_none() { now = usb().and_then(|usb| Ok((Arc::downgrade(&usb), plug(&usb)?))).ok(); }
        });
        Ok(())
    }

    pub fn remove(&self, id: &str) -> Result<(), String> { self.0.lock().unwrap().remove(id).map(drop).ok_or_else(|| format!("there is no {id}")) }
}

/// Takes the device of this kind from Windows. `place`: only the one there.
pub fn plug(usb: &Arc<Usb>, vendor: u16, product: u16, place: Option<(u8, u8)>) -> Result<u64, String> {
    let all = usbdk::devices().ok_or("UsbDk isn't installed")?;
    let device = all.iter().find(|d| (d.vendor(), d.product()) == (vendor, product) && place.is_none_or(|p| p == d.place())).ok_or("this device isn't plugged in")?;
    let held = Held::take(device).ok_or("Windows doesn't give this device away")?;
    let number = usb.plug(Arc::new(Passed { held: Arc::new(held), speed: device.speed(), usb: Arc::downgrade(usb), pipes: Mutex::default() })).ok_or("no USB port is free")?;
    crate::note!("USB: {vendor:04x}:{product:04x} is the Mac's, at speed {}", device.speed());
    Ok(number)
}

struct Passed { held: Arc<Held>, speed: u32, usb: Weak<Usb>, pipes: Mutex<HashMap<u8, Pipe>> }

enum Ask { Transfer(u64, u64, Vec<u8>), Request(u64, [u8; 8], Vec<u8>), Cancel(u64), Reset }

/// One endpoint, with a thread of its own.
struct Pipe { asks: Option<Sender<Ask>>, wake: Arc<Event> }
struct Event(Handle);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Passed {
    fn ask(&self, address: u8, ask: Ask) {
        let mut pipes = self.pipes.lock().unwrap();
        let pipe = pipes.entry(address).or_insert_with(|| {
            let (asks, taken) = channel();
            let wake = Arc::new(Event(Handle::new(unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) }).expect("an event")));
            let (held, usb, woken) = (self.held.clone(), self.usb.clone(), wake.clone());
            std::thread::spawn(move || serve(&held, &usb, address, &taken, &woken));
            Pipe { asks: Some(asks), wake }
        });
        let _ = pipe.asks.as_ref().unwrap().send(ask);
        unsafe { SetEvent(pipe.wake.0.0); }
    }
}
impl Drop for Pipe { fn drop(&mut self) { self.asks = None; unsafe { SetEvent(self.wake.0.0); } } }

impl Host for Passed {
    fn speed(&self) -> u32 { self.speed }
    fn transfer(&self, token: u64, address: u8, interrupt: bool, data: Vec<u8>) { self.ask(address, Ask::Transfer(token, if interrupt { INTERRUPT } else { BULK }, data)); }
    fn cancel(&self, token: u64, address: u8) { self.ask(address, Ask::Cancel(token)); }
    fn request(&self, token: u64, setup: [u8; 8], data: Vec<u8>) { self.ask(0, Ask::Request(token, setup, data)); }
    fn reset(&self) { self.ask(0, Ask::Reset); }
}

/// Works on an endpoint's transfers, until its Pipe is gone and all of them have ended.
fn serve(held: &Held, usb: &Weak<Usb>, address: u8, asks: &Receiver<Ask>, wake: &Event) {
    let mut jobs: VecDeque<(u64, bool, Box<Job>)> = VecDeque::new();
    let mut open = true;
    let answer = |token, end, data| if let Some(usb) = usb.upgrade() { usb.done(token, end, data); };
    while open || !jobs.is_empty() {
        while open {
            let (token, from_device, job) = match asks.try_recv() {
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => { for j in jobs.iter().rev() { held.cancel(&j.2); } open = false; break }
                Ok(Ask::Cancel(token)) => { if let Some(j) = jobs.iter().find(|j| j.0 == token) { held.cancel(&j.2); } continue }
                Ok(Ask::Reset) => { if !held.reset() { crate::note!("USB: a device couldn't be reset"); } continue }
                Ok(Ask::Transfer(token, kind, data)) => (token, address & 0x80 != 0, held.start(address, kind, address & 0x80 != 0, data)),
                Ok(Ask::Request(token, s, data)) => {
                    // What Windows' driver has to know of.
                    let done = match s {
                        [0, 9, chosen, ..] => {
                            // UsbDk starts a device in its first configuration.
                            let first = held.ask([0x80, 6, 0, 2, 0, 0, 9, 0]).is_some_and(|c| c.get(5) == Some(&chosen));
                            if !first { crate::note!("USB: the Mac chose configuration {chosen}, not the first one"); }
                            first.then_some(true)
                        }
                        [1, 11, setting, _, interface, ..] => Some(held.set_interface(interface, setting)),
                        [2, 1, 0, 0, endpoint, ..] if endpoint & 0x7f != 0 => Some(held.reset_pipe(endpoint)),
                        _ => None,
                    };
                    if let Some(ok) = done { answer(token, if ok { End::Done } else { End::Stalled }, Vec::new()); continue; }
                    let from_device = s[0] & 0x80 != 0;
                    let room = if from_device { u16::from_le_bytes([s[6], s[7]]) as usize } else { 0 };
                    (token, from_device, held.start(0, CONTROL, from_device, [&s[..], &data, &vec![0; room]].concat()))
                }
            };
            match job { Some(job) => jobs.push_back((token, from_device, job)), None => answer(token, failed(held), Vec::new()) }
        }
        let Some((_, _, front)) = jobs.front() else { if open { unsafe { WaitForSingleObject(wake.0.0, INFINITE); } } continue };
        let events = [front.event.0, wake.0.0];
        if unsafe { WaitForMultipleObjects(events.len() as u32, events.as_ptr(), 0, INFINITE) } != WAIT_OBJECT_0 { continue; }
        let (token, from_device, job) = jobs.pop_front().unwrap();
        let (end, data) = match held.end(job) {
            Ok((mut data, done)) => {
                if address == 0 { data.drain(..8); }
                data.truncate(if from_device { done } else { 0 });
                (End::Done, data)
            }
            Err(Fault::Cancelled) => (End::Cancelled, Vec::new()),
            Err(Fault::Stalled) => (End::Stalled, Vec::new()),
            Err(Fault::Failed) => (failed(held), Vec::new()),
        };
        answer(token, end, data);
    }
}

/// What a failure means: a device that doesn't tell its state any more is gone.
fn failed(held: &Held) -> End { if held.ask([0x80, 0, 0, 0, 0, 0, 2, 0]).is_some() { End::Failed } else { End::Gone } }
