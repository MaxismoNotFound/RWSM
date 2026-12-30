//! The Mac's loudspeaker or microphone: a virtio sound device with one stream, played or recorded by Windows'
//! wave functions, which follow the device chosen in Windows and convert what it can't play itself.
use crate::bus::get;
use crate::virtio::{gather, length, scatter, Kind, Queue, Request};
use rwsm_runtime::win::Handle;
use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Media::Audio::*;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

const CONTROL: usize = 0;
const PLAY: usize = 2;
const RECORD: usize = 3;

// How a request went.
const OK: u32 = 0x8000;
const BAD: u32 = 0x8001;
const UNSUPPORTED: u32 = 0x8002;
const FAILED: u32 = 0x8003;

/// Virtio's number of a format, and Windows' kind and bits of a sample.
const FORMATS: [(u8, u16, u16); 3] = [(5, 1, 16), (17, 1, 32), (19, 3, 32)];   // two whole numbers and one with a point
const RATES: [(u8, u32); 2] = [(6, 44_100), (7, 48_000)];

#[derive(Clone, Copy, PartialEq, Debug)]
struct Format { channels: u16, kind: u16, bits: u16, rate: u32 }
impl Format {
    fn frame(self) -> u16 { self.channels * self.bits / 8 }
    fn time(self, bytes: usize) -> Duration { Duration::from_secs_f64(bytes as f64 / (self.frame() as f64 * self.rate as f64)) }
    fn windows(self) -> WAVEFORMATEX { WAVEFORMATEX { wFormatTag: self.kind, nChannels: self.channels, nSamplesPerSec: self.rate, nAvgBytesPerSec: self.rate * self.frame() as u32, nBlockAlign: self.frame(), wBitsPerSample: self.bits, cbSize: 0 } }
}

struct Shared { queues: Vec<Arc<Queue>>, input: bool, bell: Handle, on: AtomicBool, end: AtomicBool }
impl Shared { fn ring(&self) { unsafe { SetEvent(self.bell.0); } } }

pub struct Sound { shared: Arc<Shared>, thread: Mutex<Option<std::thread::JoinHandle<()>>> }

impl Sound {
    pub fn new(queues: Vec<Arc<Queue>>, input: bool) -> Result<Arc<Sound>, String> {
        let bell = Handle::new(unsafe { CreateEventW(null(), 0, 0, null()) }).ok_or("Windows has no event left")?;
        let shared = Arc::new(Shared { queues, input, bell, on: Default::default(), end: Default::default() });
        let mut stream = Stream { shared: shared.clone(), format: None, running: false, wave: None, buffers: VecDeque::new(), dry: 0 };
        Ok(Arc::new(Sound { shared, thread: Mutex::new(Some(std::thread::spawn(move || stream.run()))) }))
    }
    pub fn end(&self) {
        self.shared.end.store(true, SeqCst);
        self.shared.ring();
        if let Some(t) = self.thread.lock().unwrap().take() { let _ = t.join(); }
    }
}

impl Kind for Sound {
    fn about(&self) -> (u16, u32, usize) { (25, 0x040100, 4) }
    fn features(&self) -> u64 { 0 }
    fn config(&self) -> Vec<u8> { [0u32, 1, 0].iter().flat_map(|n| n.to_le_bytes()).collect() }   // no jacks, one stream, no maps of channels
    fn start(&self, _: u64) { self.shared.on.store(true, SeqCst); }
    fn stop(&self) { self.shared.on.store(false, SeqCst); self.shared.ring(); }
    fn kick(&self, _: usize) { self.shared.ring(); }
}

/// Windows' end of the stream.
struct Wave { handle: *mut std::ffi::c_void, input: bool }

// Only the stream's own thread uses them, after they moved there with it.
unsafe impl Send for Wave {}
unsafe impl Send for Buffer {}

impl Wave {
    /// None: this PC has no such device, or doesn't let RWSM use it.
    fn open(format: Format, input: bool, bell: &Handle) -> Option<Wave> {
        let (mut handle, about) = (null_mut(), format.windows());
        let failed = unsafe { if input { waveInOpen(&mut handle, WAVE_MAPPER, &about, bell.0 as usize, 0, CALLBACK_EVENT) } else { waveOutOpen(&mut handle, WAVE_MAPPER, &about, bell.0 as usize, 0, CALLBACK_EVENT) } };
        if failed != 0 { crate::note!("Windows {} no sound (error {failed})", if input { "records" } else { "plays" }); return None; }
        let w = Wave { handle, input };
        w.run(false);   // what is handed over before the start waits
        Some(w)
    }
    fn run(&self, on: bool) { unsafe { match (self.input, on) { (true, true) => waveInStart(self.handle), (true, false) => waveInStop(self.handle), (false, true) => waveOutRestart(self.handle), (false, false) => waveOutPause(self.handle) }; } }
    fn add(&self, b: &mut Buffer) -> bool {
        const SIZE: u32 = size_of::<WAVEHDR>() as u32;
        b.head.lpData = b.data.as_mut_ptr();
        b.head.dwBufferLength = b.data.len() as u32;
        unsafe { if self.input { waveInPrepareHeader(self.handle, &mut *b.head, SIZE) == 0 && waveInAddBuffer(self.handle, &mut *b.head, SIZE) == 0 } else { waveOutPrepareHeader(self.handle, &mut *b.head, SIZE) == 0 && waveOutWrite(self.handle, &mut *b.head, SIZE) == 0 } }
    }
    fn remove(&self, b: &mut Buffer) { unsafe { if self.input { waveInUnprepareHeader(self.handle, &mut *b.head, size_of::<WAVEHDR>() as u32) } else { waveOutUnprepareHeader(self.handle, &mut *b.head, size_of::<WAVEHDR>() as u32) }; } }
    /// Gives all buffers back at once.
    fn reset(&self) { unsafe { if self.input { waveInReset(self.handle) } else { waveOutReset(self.handle) }; } }
}
impl Drop for Wave { fn drop(&mut self) { unsafe { if self.input { waveInClose(self.handle) } else { waveOutClose(self.handle) }; } } }

/// A piece of sound from or for macOS. `due`: when it would be over, where Windows has no device.
struct Buffer { request: Request, data: Vec<u8>, head: Box<WAVEHDR>, given: bool, due: Option<Instant> }
impl Buffer {
    /// Windows sets this from another thread.
    fn done(&self) -> bool { if self.given { unsafe { (&raw const self.head.dwFlags).read_volatile() & WHDR_DONE != 0 } } else { self.due.is_some_and(|at| at <= Instant::now()) } }
}

struct Stream {
    shared: Arc<Shared>, format: Option<Format>, running: bool, wave: Option<Wave>, buffers: VecDeque<Buffer>,
    /// How often Windows had nothing left to play.
    dry: u32,
}

impl Stream {
    fn queue(&self) -> &Arc<Queue> { &self.shared.queues[if self.shared.input { RECORD } else { PLAY }] }

    fn run(&mut self) {
        loop {
            // Without a device nothing rings when a piece is over.
            let wait = self.buffers.front().filter(|_| self.running).and_then(|b| b.due).map_or(INFINITE, |at| at.saturating_duration_since(Instant::now()).as_millis() as u32 + 1);
            unsafe { WaitForSingleObject(self.shared.bell.0, wait); }
            let end = self.shared.end.load(SeqCst);
            if end || !self.shared.on.load(SeqCst) {
                self.release();
                self.format = None;
                if end { return; }
                continue;
            }
            self.finish();
            while let Some(request) = self.shared.queues[CONTROL].next() {
                let mut asked = vec![0; length(&request.read).min(64)];
                gather(&request.read, 0, &mut asked);
                let answer = self.answer(&asked);
                let n = scatter(&request.write, 0, &answer);
                self.shared.queues[CONTROL].done([(request, n as u32)]);
            }
            while let Some(request) = self.queue().next() { self.take(request); }
        }
    }

    /// Answers a request about the stream.
    fn answer(&mut self, asked: &[u8]) -> Vec<u8> {
        let word = |at: u64| get(asked, at, 4) as u32;
        let code = match word(0) {
            0x100 => {   // what it can do: (first stream, number of streams)
                if (word(4), word(8)) != (0, 1) { return BAD.to_le_bytes().into(); }
                let bits = |numbers: &mut dyn Iterator<Item = u8>| numbers.fold(0u64, |all, n| all | 1 << n);
                let (formats, rates) = (bits(&mut FORMATS.iter().map(|f| f.0)), bits(&mut RATES.iter().map(|r| r.0)));
                return [&OK.to_le_bytes()[..], &[0; 8], &formats.to_le_bytes(), &rates.to_le_bytes(), &[self.shared.input as u8, 1, 2, 0, 0, 0, 0, 0]].concat();
            }
            0x101..=0x105 if word(4) != 0 => BAD,
            0x101 => {
                let b = |i: usize| asked.get(i).copied().unwrap_or(0);
                let (format, rate) = (FORMATS.iter().find(|f| f.0 == b(21)), RATES.iter().find(|r| r.0 == b(22)));
                match (format, rate, b(20)) {
                    (Some(f), Some(r), channels @ 1..=2) => { self.release(); self.format = Some(Format { channels: channels as u16, kind: f.1, bits: f.2, rate: r.1 }); OK }
                    _ => UNSUPPORTED,
                }
            }
            0x102 => match self.format {
                Some(format) => { self.release(); self.wave = Wave::open(format, self.shared.input, &self.shared.bell); OK }
                None => BAD,
            },
            0x103 => { self.release(); OK }
            start @ (0x104 | 0x105) => {
                self.running = start == 0x104;
                if let Some(w) = &self.wave { w.run(self.running); }
                // The time stood still for what waits.
                let mut at = Instant::now();
                if let Some(f) = self.format { for b in self.buffers.iter_mut().filter(|b| !b.given) { at += f.time(b.data.len()); b.due = self.running.then_some(at); } }
                OK
            }
            _ => UNSUPPORTED,
        };
        code.to_le_bytes().into()
    }

    /// Hands a piece to Windows: sound to play, or room to record.
    fn take(&mut self, request: Request) {
        // Past the number of the stream; before the status, which macOS may put in the same piece of memory.
        let data = if self.shared.input { vec![0; length(&request.write).saturating_sub(8)] } else { let mut d = vec![0; length(&request.read).saturating_sub(4)]; gather(&request.read, 4, &mut d); d };
        let mut b = Buffer { request, data, head: Box::default(), given: false, due: None };
        let Some(format) = self.format.filter(|_| !b.data.is_empty()) else { return self.give_back(b, FAILED) };
        if let Some(w) = &self.wave {
            if self.running && self.buffers.is_empty() { self.dry += 1; }
            b.given = w.add(&mut b);
        }
        if !b.given && self.running { b.due = Some(self.buffers.back().and_then(|l| l.due).unwrap_or_else(Instant::now).max(Instant::now()) + format.time(b.data.len())); }
        self.buffers.push_back(b);
    }

    /// Gives macOS what is over.
    fn finish(&mut self) { while self.buffers.front().is_some_and(Buffer::done) { let b = self.buffers.pop_front().unwrap(); self.give_back(b, OK); } }

    fn give_back(&self, mut b: Buffer, status: u32) {
        if let (Some(w), true) = (&self.wave, b.given) { w.remove(&mut b); }
        let status = [status.to_le_bytes(), [0; 4]].concat();
        let written = if self.shared.input {
            let n = if b.given { (b.head.dwBytesRecorded as usize).min(b.data.len()) } else { b.data.len() };   // silence without a device
            scatter(&b.request.write, 0, &b.data[..n]);
            n + scatter(&b.request.write, b.data.len(), &status)
        } else { scatter(&b.request.write, 0, &status) };
        self.queue().done([(b.request, written as u32)]);
    }

    /// Stops, and gives everything back.
    fn release(&mut self) {
        if let Some(w) = &self.wave { w.reset(); }
        while let Some(b) = self.buffers.pop_front() { self.give_back(b, OK); }
        if self.wave.take().is_some() { crate::note!("sound: {} ended, Windows ran out of it {} times", if self.shared.input { "recording" } else { "playing" }, std::mem::take(&mut self.dry).saturating_sub(1)); }
        self.running = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_for_its_stream() {
        let shared = Arc::new(Shared { queues: Vec::new(), input: true, bell: Handle::new(unsafe { CreateEventW(null(), 0, 0, null()) }).unwrap(), on: Default::default(), end: Default::default() });
        let mut s = Stream { shared, format: None, running: false, wave: None, buffers: VecDeque::new(), dry: 0 };
        let mut ask = |words: &[u32], last: [u8; 4]| s.answer(&[words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>(), last.to_vec()].concat());
        let about = ask(&[0x100, 0, 1, 32], [0; 4]);
        assert_eq!((about.len(), &about[..4], get(&about, 12, 8), get(&about, 20, 8), &about[28..31]), (36, &OK.to_le_bytes()[..], 1 << 5 | 1 << 17 | 1 << 19, 0xc0, &[1, 1, 2][..]));
        assert_eq!(ask(&[0x100, 1, 1, 32], [0; 4]), BAD.to_le_bytes());
        assert_eq!(ask(&[0x102, 0], [0; 4]), BAD.to_le_bytes());   // no format yet
        assert_eq!(ask(&[0x101, 0, 4096, 1024, 0], [2, 5, 1, 0]), UNSUPPORTED.to_le_bytes());   // 8000 Hz
        assert_eq!(ask(&[0x101, 0, 4096, 1024, 0], [2, 19, 7, 0]), OK.to_le_bytes());
        assert_eq!(ask(&[0x101, 1, 4096, 1024, 0], [2, 19, 7, 0]), BAD.to_le_bytes());
        assert_eq!(ask(&[0x200, 0], [0; 4]), UNSUPPORTED.to_le_bytes());
        let f = s.format.unwrap();
        assert_eq!((f, f.frame(), f.time(48_000 * 8)), (Format { channels: 2, kind: 3, bits: 32, rate: 48_000 }, 8, Duration::from_secs(1)));
    }
}
