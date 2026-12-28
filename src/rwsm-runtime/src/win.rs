//! Small helpers around Windows' API.
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Globalization::{MultiByteToWideChar, WideCharToMultiByte, CP_ACP};
use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

/// Zero-terminated UTF-16.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// The text up to the first zero.
pub fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

/// Text from a file older versions wrote in Windows' own code page; newer ones write UTF-8.
pub fn decode(bytes: &[u8]) -> OsString {
    if let Ok(s) = std::str::from_utf8(bytes) { return s.into(); }
    let mut wide = vec![0u16; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    OsString::from_wide(&wide[..n.max(0) as usize])
}

/// In Windows' own code page, as programs that aren't Unicode get their command line.
pub fn ansi(s: impl AsRef<OsStr>) -> Vec<u8> {
    let wide: Vec<u16> = s.as_ref().encode_wide().collect();
    let mut bytes = vec![0u8; wide.len() * 4];
    let n = unsafe { WideCharToMultiByte(CP_ACP, 0, wide.as_ptr(), wide.len() as i32, bytes.as_mut_ptr(), bytes.len() as i32, std::ptr::null(), std::ptr::null_mut()) };
    bytes.truncate(n.max(0) as usize);
    bytes
}

/// A text value of the registry.
pub fn reg_string(root: HKEY, key: &str, name: &str) -> Option<String> {
    let mut value = [0u16; 1024];
    let mut size = size_of_val(&value) as u32;
    let rc = unsafe { RegGetValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), value.as_mut_ptr().cast(), &mut size) };
    (rc == 0).then(|| from_wide(&value))
}

/// Sets a text value in the user's part of the registry. An empty name is the key's own value.
pub fn set_user_reg_string(key: &str, name: &str, value: &str) -> bool {
    let value = wide(value);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), REG_SZ, value.as_ptr().cast(), size_of_val(&value[..]) as u32) == 0 }
}

/// A handle that closes itself.
pub struct Handle(pub HANDLE);
impl Handle {
    /// None for both of Windows' "no handle" values.
    pub fn new(h: HANDLE) -> Option<Handle> { (!h.is_null() && h != INVALID_HANDLE_VALUE).then_some(Handle(h)) }
}
impl Drop for Handle {
    fn drop(&mut self) { unsafe { CloseHandle(self.0); } }
}
// A Windows handle belongs to the process, not to a thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// RWSM's window (src/rwsm-manager), to own the file dialogs shown for it. WinUI names the class; the
/// title is the same in every language and on every page. Null when it isn't open.
pub fn manager_window() -> HWND { unsafe { FindWindowW(wide("WinUIDesktopWin32WindowClass").as_ptr(), wide("RWSM").as_ptr()) } }

/// Milliseconds since Windows started.
pub fn ticks() -> u64 {
    let mut n = 0;   // of 100 ns; GetTickCount64 moves in steps of 16 ms, too coarse to pace input
    unsafe { windows_sys::Win32::System::WindowsProgramming::QueryInterruptTimePrecise(&mut n); }
    n / 10_000
}

/// A secret of these ASCII characters.
pub fn random_text(characters: &str, length: usize) -> String {
    (0..length).map(|_| {
        let mut n = [0u8; 4];
        let done = unsafe { BCryptGenRandom(std::ptr::null_mut(), n.as_mut_ptr(), 4, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        assert_eq!(done, 0, "Windows has no random numbers");
        characters.as_bytes()[u32::from_le_bytes(n) as usize % characters.len()] as char
    }).collect()
}

/// Windows doesn't go to sleep by itself while this thread lives; the screen may still turn off.
pub fn keep_awake() { unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED); } }

/// The folder this program is in.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default()
}
