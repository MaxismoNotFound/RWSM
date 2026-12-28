//! Windows' clipboard: its text, and a call for each change made by another program.
use crate::win::{from_wide, wide};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{GlobalFree, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

type OnChange = Box<dyn Fn(String) + Send + Sync>;
static ON_CHANGE: OnceLock<OnChange> = OnceLock::new();
/// The text macOS and Windows both have, so that what came from macOS isn't sent back to it.
static SHARED: Mutex<String> = Mutex::new(String::new());
fn shared() -> std::sync::MutexGuard<'static, String> { SHARED.lock().unwrap_or_else(|e| e.into_inner()) }

struct Open;
impl Drop for Open { fn drop(&mut self) { unsafe { CloseClipboard(); } } }

/// One program at a time has the clipboard open, and the one that just copied, Windows' clipboard
/// history and clipboard managers all open it right after a change. One try lost the text in either
/// direction, so this tries for up to a second.
fn open(owner: HWND) -> Option<Open> {
    for _ in 0..40 {
        if unsafe { OpenClipboard(owner) } != 0 { return Some(Open); }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

pub fn text() -> Option<String> {
    let _open = open(null_mut())?;
    unsafe {
        let data = GetClipboardData(CF_UNICODETEXT as u32);
        if data.is_null() { return None; }
        let p = GlobalLock(data);
        if p.is_null() { return None; }
        let text = from_wide(std::slice::from_raw_parts(p.cast(), GlobalSize(data) / 2));
        GlobalUnlock(data);
        Some(text)
    }
}

/// Puts text on the clipboard. `watch` isn't told of it.
pub fn set_text(text: &str) -> bool {
    let Some(_open) = open(null_mut()) else { return false };
    *shared() = text.into();
    let text = wide(text);
    unsafe {
        let data = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]));
        if data.is_null() { return false; }
        let p = GlobalLock(data);
        if p.is_null() { GlobalFree(data); return false; }
        std::ptr::copy_nonoverlapping(text.as_ptr(), p.cast(), text.len());
        GlobalUnlock(data);
        EmptyClipboard();
        let set = !SetClipboardData(CF_UNICODETEXT as u32, data).is_null();
        if !set { GlobalFree(data); }
        set
    }
}

/// Calls this with the text each time another program copies some, for as long as this one runs.
pub fn watch(on_change: impl Fn(String) + Send + Sync + 'static) {
    if ON_CHANGE.set(Box::new(on_change)).is_err() { return; }
    std::thread::spawn(|| unsafe {
        let class = wide("RwsmClipboardMonitorClass");
        let instance = GetModuleHandleW(null());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: instance, lpszClassName: class.as_ptr(), ..Default::default() });
        let window = CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), instance, null());
        AddClipboardFormatListener(window);
        let mut message = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 { DispatchMessageW(&message); }
    });
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message != WM_CLIPBOARDUPDATE { return unsafe { DefWindowProcW(window, message, w, l) }; }
    if let (Some(on_change), Some(text)) = (ON_CHANGE.get(), text()) {
        if std::mem::replace(&mut *shared(), text.clone()) != text { on_change(text); }
    }
    0
}
