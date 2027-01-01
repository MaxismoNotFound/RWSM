//! macOS's screen in memory that RWSM's own engine shares with the service: macOS draws into it, the engine
//! notes which pages changed, and the service copies those. Nothing is sent, and nothing runs while nobody looks.
use crate::win::{wide, Handle};
use std::ptr::null;
use std::sync::atomic::{fence, AtomicU64, Ordering::SeqCst};
use std::time::Duration;
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Threading::*;

/// The screen's memory.
pub const MEMORY: usize = 64 << 20;
const PAGE: usize = 4096;

/// What stands before it, in a page of its own that macOS can't reach.
#[repr(C)]
struct Header {
    /// Width, height and pixels from one line to the next, 16 bits each. 0: there is no picture.
    size: AtomicU64,
    /// Where the picture starts.
    start: AtomicU64,
    /// The pages that changed since the service took them, a bit each.
    changed: [AtomicU64; MEMORY / PAGE / 64],
}
const _: () = assert!(size_of::<Header>() <= PAGE);

/// A picture's width, height, pixels from one line to the next, and first byte.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Size { pub w: usize, pub h: usize, pub line: usize, pub start: usize }

impl Size {
    /// The bytes from its start to its end. None: it doesn't fit, or there is none.
    pub fn bytes(&self) -> Option<usize> { (self.w > 0 && self.h > 0 && self.line >= self.w && self.start + self.line * self.h * 4 <= MEMORY).then_some(self.line * self.h * 4) }
}

pub struct Frames { view: MEMORY_MAPPED_VIEW_ADDRESS, _section: Handle, asked: Handle, told: Handle }
unsafe impl Send for Frames {}
unsafe impl Sync for Frames {}

impl Frames {
    /// The engine's end. `id`: its process id.
    pub fn new(id: u32) -> Option<Frames> {
        let section = Handle::new(unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, (PAGE + MEMORY) as u32, name(id, "").as_ptr()) })?;
        let event = |what| Handle::new(unsafe { CreateEventW(null(), 0, 0, name(id, what).as_ptr()) });
        Frames::view(section, event("-asked")?, event("-told")?)
    }

    /// The service's end. None: this isn't RWSM's engine.
    pub fn open(id: u32) -> Option<Frames> {
        let section = Handle::new(unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, name(id, "").as_ptr()) })?;
        let event = |what| Handle::new(unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE, 0, name(id, what).as_ptr()) });
        let f = Frames::view(section, event("-asked")?, event("-told")?)?;
        f.mark_all();   // it has none of it yet
        Some(f)
    }

    fn view(section: Handle, asked: Handle, told: Handle) -> Option<Frames> {
        let view = unsafe { MapViewOfFile(section.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, PAGE + MEMORY) };
        (!view.Value.is_null()).then_some(Frames { view, _section: section, asked, told })
    }

    fn header(&self) -> &Header { unsafe { &*self.view.Value.cast() } }
    pub fn pixels(&self) -> *mut u8 { unsafe { self.view.Value.cast::<u8>().add(PAGE) } }

    pub fn size(&self) -> Size {
        let (size, start) = (self.header().size.load(SeqCst), self.header().start.load(SeqCst));
        let part = |i: u32| (size >> (i * 16)) as usize & 0xffff;
        Size { w: part(0), h: part(1), line: part(2), start: start as usize }
    }
    /// The picture is another one from now on.
    pub fn set_size(&self, s: Size) {
        self.header().size.store(s.w as u64 | (s.h as u64) << 16 | (s.line as u64) << 32, SeqCst);
        self.header().start.store(s.start as u64, SeqCst);
        self.mark_all();
    }

    fn mark_all(&self) { for c in &self.header().changed { c.store(u64::MAX, SeqCst); } self.tell(); }
    /// Notes changed pages, from the page `first` on, which is a multiple of 64. False: there are none.
    pub fn mark(&self, first: usize, pages: &[u64]) -> bool {
        for (c, bits) in self.header().changed[first / 64..].iter().zip(pages) { c.fetch_or(*bits, SeqCst); }
        pages.iter().any(|&bits| bits != 0)
    }

    pub fn tell(&self) { unsafe { SetEvent(self.told.0); } }
    /// Waits until the service wants to know of changes.
    pub fn wait_for_question(&self) { unsafe { WaitForSingleObject(self.asked.0, INFINITE); } }
    /// Asks for the next change; also wakes the engine's own thread, to end it.
    pub fn ask(&self) { unsafe { SetEvent(self.asked.0); } }
    /// Waits for a change. False: there was none in this time.
    pub fn wait(&self, time: Duration) -> bool { unsafe { WaitForSingleObject(self.told.0, time.as_millis() as u32) == WAIT_OBJECT_0 } }

    /// Brings a copy of the picture, without gaps between its lines, up to date. Gives the part that differs now
    /// (left, top, right, bottom; the last ones outside).
    pub fn copy(&self, size: Size, to: &mut [u8]) -> Option<[usize; 4]> { self.copy_each(size, to, |_, _, _| ()) }
    /// The same, and tells `each` piece of a row that differs: y, from which x and to which.
    pub fn copy_each(&self, size: Size, to: &mut [u8], mut each: impl FnMut(usize, usize, usize)) -> Option<[usize; 4]> {
        let (w, bytes) = (size.w * 4, size.bytes()?);
        if to.len() != w * size.h { return None; }
        // First the marks, then the pixels: what is drawn meanwhile is marked again.
        let first = size.start / PAGE;
        let marks: Vec<u64> = self.header().changed[first / 64..=(size.start + bytes - 1) / PAGE / 64].iter().map(|c| c.swap(0, SeqCst)).collect();
        fence(SeqCst);
        let marked = |page: usize| { let i = page - first / 64 * 64; marks[i / 64] >> (i % 64) & 1 != 0 };
        let mut part: Option<[usize; 4]> = None;
        let mut now = [0u8; PAGE];
        for (y, row) in to.chunks_exact_mut(w).enumerate() {
            let from = size.start + y * size.line * 4;
            let mut x = 0;
            while x < w {
                let n = (PAGE - (from + x) % PAGE).min(w - x);
                if marked((from + x) / PAGE) {
                    unsafe { std::ptr::copy_nonoverlapping(self.pixels().add(from + x), now.as_mut_ptr(), n); }
                    if row[x..x + n] != now[..n] {
                        row[x..x + n].copy_from_slice(&now[..n]);
                        each(y, x / 4, (x + n).div_ceil(4));
                        let p = part.get_or_insert([usize::MAX, y, 0, 0]);
                        *p = [p[0].min(x / 4), p[1], p[2].max((x + n).div_ceil(4)), y + 1];
                    }
                }
                x += n;
            }
        }
        part
    }
}
impl Drop for Frames { fn drop(&mut self) { unsafe { UnmapViewOfFile(self.view); } } }

fn name(id: u32, what: &str) -> Vec<u16> { wide(format!("Local\\RWSM-screen-{id}{what}")) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_only_what_changed() {
        let id = u32::MAX - std::process::id();   // no process has this one
        assert!(Frames::open(id).is_none());
        let engine = Frames::new(id).unwrap();
        // Lines longer than the picture, which starts in the middle of a page.
        let size = Size { w: 1000, h: 300, line: 1100, start: 70 * PAGE + 400 };
        engine.set_size(size);
        let service = Frames::open(id).unwrap();
        assert_eq!(service.size(), size);
        let mut copy = vec![1; 1000 * 300 * 4];
        assert_eq!(service.copy(size, &mut copy), Some([0, 0, 1000, 300]));
        assert!(copy.iter().all(|&b| b == 0) && service.copy(size, &mut copy).is_none());

        let at = size.start + (200 * 1100 + 500) * 4;
        unsafe { engine.pixels().add(at).write(7); }
        assert!(service.copy(size, &mut copy).is_none());   // nobody said so
        let page = at / PAGE;
        let mut marks = vec![0; page / 64];
        marks[page / 64 - 1] = 1 << (page % 64);
        assert!(engine.mark(64, &marks) && !engine.mark(0, &[0]));
        engine.tell();
        assert!(service.wait(Duration::from_secs(5)));
        let mut pieces = Vec::new();
        let part = service.copy_each(size, &mut copy, |y, from, to| pieces.push([from, y, to, y + 1])).unwrap();
        assert_eq!(pieces, [part]);
        assert!(copy[(200 * 1000 + 500) * 4] == 7 && (part[1], part[3]) == (200, 201) && part[0] <= 500 && part[2] > 500);
        // One that doesn't fit isn't read.
        assert!(service.copy(Size { h: 60_000, ..size }, &mut copy).is_none() && Size::default().bytes().is_none());
    }
}
