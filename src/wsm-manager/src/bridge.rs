//! The C++ shared with wsmd (src/wsm-runtime/src/manager_bridge.cpp).
use std::ffi::{c_char, CStr, CString};
use std::sync::LazyLock;

extern "C" {
    fn wsm_bridge_root(out: *mut c_char, size: usize);
    fn wsm_bridge_service_listening() -> bool;
    fn wsm_bridge_port_conflict(out: *mut u16, size: usize);
    fn wsm_bridge_password_pending(root: *const c_char) -> bool;
    fn wsm_bridge_password_reconcile(root: *const c_char, error: *mut c_char, size: usize) -> bool;
    fn wsm_bridge_password_read(root: *const c_char, out: *mut c_char, size: usize) -> bool;
    fn wsm_bridge_password_change(root: *const c_char, password: *const c_char, error: *mut c_char, size: usize) -> bool;
    fn wsm_bridge_log_error(root: *const c_char, text: *const c_char);
}

/// The WSM folder, in the bytes the C++ side uses (the ANSI code page).
static ROOT: LazyLock<CString> = LazyLock::new(|| buffer(|out, size| unsafe { wsm_bridge_root(out, size) }).1);

fn buffer<R>(f: impl FnOnce(*mut c_char, usize) -> R) -> (R, CString) {
    let mut buf = [0 as c_char; 2048];
    let r = f(buf.as_mut_ptr(), buf.len());
    (r, unsafe { CStr::from_ptr(buf.as_ptr()) }.to_owned())
}

fn result(r: (bool, CString)) -> Result<String, String> {
    let text = r.1.to_string_lossy().into_owned();
    if r.0 { Ok(text) } else { Err(text) }
}

pub fn root() -> std::path::PathBuf {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    let bytes = ROOT.as_bytes();
    let mut wide = vec![0u16; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize]).into()
}

pub fn service_listening() -> bool {
    unsafe { wsm_bridge_service_listening() }
}

pub fn port_conflict() -> Option<String> {
    let mut buf = [0u16; 1024];
    unsafe { wsm_bridge_port_conflict(buf.as_mut_ptr(), buf.len()) };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
}

pub fn password_pending() -> bool {
    unsafe { wsm_bridge_password_pending(ROOT.as_ptr()) }
}

pub fn password_reconcile() -> Result<String, String> {
    result(buffer(|e, n| unsafe { wsm_bridge_password_reconcile(ROOT.as_ptr(), e, n) }))
}

pub fn password_read() -> Result<String, String> {
    result(buffer(|e, n| unsafe { wsm_bridge_password_read(ROOT.as_ptr(), e, n) }))
}

/// `password` is printable ASCII (the caller checks), so it holds no NUL.
pub fn password_change(password: &str) -> Result<String, String> {
    let password = CString::new(password).map_err(|_| "Use standard printable characters without line breaks.".to_string())?;
    result(buffer(|e, n| unsafe { wsm_bridge_password_change(ROOT.as_ptr(), password.as_ptr(), e, n) }))
}

pub fn log_error(text: &str) {
    if let Ok(text) = CString::new(text) {
        unsafe { wsm_bridge_log_error(ROOT.as_ptr(), text.as_ptr()) }
    }
}
