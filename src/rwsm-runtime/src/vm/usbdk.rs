//! UsbDk, a driver that takes a USB device away from Windows for as long as a program holds it (Apache 2.0,
//! github.com/daynix/UsbDk). Written from the interface in its UsbDkHelper.h and UsbDkData.h. The user
//! installs it; without it no device can be given to macOS.
use crate::win::{wide, Handle};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::core::s;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::IO::*;

/// A device's names in Windows.
#[repr(C)]
#[derive(Clone, Copy)]
struct Id([u16; 400]);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Device { id: Id, hub: u64, port: u64, speed: u64, pub descriptor: [u8; 18] }
const _: () = assert!(size_of::<Device>() == 848);

impl Device {
    pub fn vendor(&self) -> u16 { u16::from_le_bytes([self.descriptor[8], self.descriptor[9]]) }
    pub fn product(&self) -> u16 { u16::from_le_bytes([self.descriptor[10], self.descriptor[11]]) }
    /// Where it is plugged in.
    pub fn place(&self) -> (u8, u8) { (self.hub as u8, self.port as u8) }
    /// In USB's numbers: 1 full, 2 low, 3 high, 4 super.
    pub fn speed(&self) -> u32 { match self.speed { 1 => 2, 2 => 1, 4 => 4, _ => 3 } }
}

#[repr(C)]
struct Request { endpoint: u64, buffer: *mut u8, length: u64, kind: u64, packets: u64, packet_list: *mut c_void, done: u64, status: u64, packet_results: *mut c_void }
const _: () = assert!(size_of::<Request>() == 72);

type Pipe = unsafe extern "C" fn(HANDLE, *mut Request, *mut OVERLAPPED) -> i32;

#[derive(Clone, Copy)]
struct Library {
    list: unsafe extern "C" fn(*mut *mut Device, *mut u32) -> i32,
    free_list: unsafe extern "C" fn(*mut Device),
    take: unsafe extern "C" fn(*const Id) -> HANDLE,
    give_back: unsafe extern "C" fn(HANDLE) -> i32,
    write: Pipe,
    read: Pipe,
    reset_pipe: unsafe extern "C" fn(HANDLE, u64) -> i32,
    set_interface: unsafe extern "C" fn(HANDLE, u64, u64) -> i32,
    reset: unsafe extern "C" fn(HANDLE) -> i32,
    system_handle: unsafe extern "C" fn(HANDLE) -> HANDLE,
}

impl Library {
    /// None: UsbDk isn't installed. It stays loaded.
    fn load() -> Option<Library> {
        unsafe {
            let dll = LoadLibraryExW(wide("UsbDkHelper.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if dll.is_null() { return None; }
            macro_rules! function { ($name:literal) => { std::mem::transmute(GetProcAddress(dll, s!($name))?) }; }
            Some(Library {
                list: function!("UsbDk_GetDevicesList"), free_list: function!("UsbDk_ReleaseDevicesList"), take: function!("UsbDk_StartRedirect"), give_back: function!("UsbDk_StopRedirect"),
                write: function!("UsbDk_WritePipe"), read: function!("UsbDk_ReadPipe"), reset_pipe: function!("UsbDk_ResetPipe"), set_interface: function!("UsbDk_SetAltsetting"),
                reset: function!("UsbDk_ResetDevice"), system_handle: function!("UsbDk_GetRedirectorSystemHandle"),
            })
        }
    }
}

/// What is plugged into this PC. None: UsbDk isn't installed or doesn't answer.
pub fn devices() -> Option<Vec<Device>> {
    let library = Library::load()?;
    let (mut list, mut count) = (null_mut(), 0);
    unsafe {
        if (library.list)(&mut list, &mut count) == 0 { return None; }
        let all = if list.is_null() { Vec::new() } else { std::slice::from_raw_parts(list, count as usize).to_vec() };
        if !list.is_null() { (library.free_list)(list); }
        Some(all)
    }
}

/// Why a transfer didn't end well.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault { Stalled, Cancelled, Failed }

/// A device that this program holds. Windows gets it back at the end.
pub struct Held { library: Library, handle: HANDLE, system: HANDLE }
unsafe impl Send for Held {}
unsafe impl Sync for Held {}

/// A transfer on its way. It has to stay where it is until it has ended.
pub struct Job { over: OVERLAPPED, pub event: Handle, request: Request, data: Vec<u8> }
unsafe impl Send for Job {}

pub const CONTROL: u64 = 0;
pub const BULK: u64 = 1;
pub const INTERRUPT: u64 = 2;

impl Held {
    pub fn take(device: &Device) -> Option<Held> {
        let library = Library::load()?;
        let handle = unsafe { (library.take)(&device.id) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE { return None; }
        Some(Held { library, handle, system: unsafe { (library.system_handle)(handle) } })
    }

    /// Starts a transfer. `data`: for a control request the request itself, then its data. None: it can't be started.
    pub fn start(&self, address: u8, kind: u64, from_device: bool, mut data: Vec<u8>) -> Option<Box<Job>> {
        let event = Handle::new(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        let request = Request { endpoint: address as u64, buffer: data.as_mut_ptr(), length: data.len() as u64, kind, packets: 0, packet_list: null_mut(), done: 0, status: 0, packet_results: null_mut() };
        let mut job = Box::new(Job { over: OVERLAPPED { hEvent: event.0, ..Default::default() }, event, request, data });
        let (request, over): (*mut Request, *mut OVERLAPPED) = (&mut job.request, &mut job.over);
        let started = unsafe { (if from_device { self.library.read } else { self.library.write })(self.handle, request, over) };
        (started != 0).then_some(job)
    }

    pub fn cancel(&self, job: &Job) { unsafe { CancelIoEx(self.system, &job.over); } }

    /// Waits for a transfer's end. Gives its buffer and how many bytes were transferred.
    pub fn end(&self, mut job: Box<Job>) -> Result<(Vec<u8>, usize), Fault> {
        const STALLED: [u32; 2] = [0xc000_0004, 0xc000_0030];
        const CANCELLED: u32 = 0xc001_0000;
        let mut n = 0;
        let (ok, error) = unsafe { (GetOverlappedResult(self.system, &job.over, &mut n, 1) != 0, GetLastError()) };
        // The driver has written these two.
        let (done, status) = unsafe { (std::ptr::read_volatile(&job.request.done) as usize, std::ptr::read_volatile(&job.request.status) as u32) };
        if ok && status == 0 { let data = std::mem::take(&mut job.data); let done = done.min(data.len()); return Ok((data, done)); }
        Err(if !ok && error == ERROR_OPERATION_ABORTED || status == CANCELLED { Fault::Cancelled } else if ok && STALLED.contains(&status) { Fault::Stalled } else { Fault::Failed })
    }

    /// A request that is waited for, at most two seconds. Gives the device's answer.
    pub fn ask(&self, setup: [u8; 8]) -> Option<Vec<u8>> {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let job = self.start(0, CONTROL, true, [&setup[..], &vec![0; len]].concat())?;
        if unsafe { WaitForSingleObject(job.event.0, 2000) } != WAIT_OBJECT_0 { self.cancel(&job); }
        let (data, done) = self.end(job).ok()?;
        Some(data[8..][..done.min(len)].to_vec())
    }

    /// Ends an endpoint's stall, on both sides.
    pub fn reset_pipe(&self, address: u8) -> bool { unsafe { (self.library.reset_pipe)(self.handle, address as u64) != 0 } }
    pub fn set_interface(&self, interface: u8, setting: u8) -> bool { unsafe { (self.library.set_interface)(self.handle, interface as u64, setting as u64) != 0 } }
    pub fn reset(&self) -> bool { unsafe { (self.library.reset)(self.handle) != 0 } }
}

impl Drop for Held { fn drop(&mut self) { unsafe { (self.library.give_back)(self.handle); } } }
