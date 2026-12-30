//! A file that several threads read and write at the same time.
use std::io::{Error, ErrorKind, Result};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

pub struct File(std::fs::File);

struct Event(HANDLE);
impl Drop for Event { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }
// With one event per thread, requests on one handle don't wait for each other.
thread_local!(static EVENT: Event = Event(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }));

impl File {
    /// Nobody else may write the file meanwhile, and with `write`, nobody may even open it to write.
    pub fn open(path: &Path, write: bool) -> Result<File> {
        std::fs::OpenOptions::new().read(true).write(write).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OVERLAPPED).open(path).map(File)
    }

    pub fn create(path: &Path) -> Result<File> {
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OVERLAPPED).open(path).map(File)
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> Result<u64> { self.0.metadata().map(|m| m.len()) }

    fn transfer(&self, offset: u64, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32) -> Result<usize> {
        EVENT.with(|event| unsafe {
            let handle = self.0.as_raw_handle() as HANDLE;
            let mut o: OVERLAPPED = std::mem::zeroed();
            o.Anonymous.Anonymous.Offset = offset as u32;
            o.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
            o.hEvent = event.0;
            let mut n = 0;
            if start(handle, &mut o) == 0 {
                match GetLastError() { ERROR_IO_PENDING => { WaitForSingleObject(event.0, INFINITE); } ERROR_HANDLE_EOF => return Ok(0), e => return Err(Error::from_raw_os_error(e as i32)) }
            }
            if GetOverlappedResult(handle, &o, &mut n, 1) == 0 { let e = GetLastError(); return if e == ERROR_HANDLE_EOF { Ok(0) } else { Err(Error::from_raw_os_error(e as i32)) }; }
            Ok(n as usize)
        })
    }

    /// What lies past the end of the file reads as zeros.
    pub fn read(&self, mut offset: u64, mut to: &mut [u8]) -> Result<()> {
        while !to.is_empty() {
            let part = to.len().min(1 << 30) as u32;
            let n = self.transfer(offset, |h, o| unsafe { ReadFile(h, to.as_mut_ptr(), part, std::ptr::null_mut(), o) })?;
            if n == 0 { to.fill(0); break; }
            to = &mut to[n..];
            offset += n as u64;
        }
        Ok(())
    }

    pub fn write(&self, mut offset: u64, mut from: &[u8]) -> Result<()> {
        while !from.is_empty() {
            let part = from.len().min(1 << 30) as u32;
            let n = self.transfer(offset, |h, o| unsafe { WriteFile(h, from.as_ptr(), part, std::ptr::null_mut(), o) })?;
            if n == 0 { return Err(ErrorKind::WriteZero.into()); }
            from = &from[n..];
            offset += n as u64;
        }
        Ok(())
    }

    /// Everything written so far is on the drive.
    pub fn sync(&self) -> Result<()> { self.0.sync_all() }
}
