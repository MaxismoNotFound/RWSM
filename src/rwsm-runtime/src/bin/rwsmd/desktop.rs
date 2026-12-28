//! What the service has on the Windows desktop itself: the icon next to the clock, the file dialogs, the
//! goodbye when Windows shuts down, and nothing of QEMU's own windows.
use crate::{open_manager, service, Service};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;
use std::thread::{self, sleep};
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use rwsm_runtime::runtime::State;
use rwsm_runtime::win::{self, wide, Handle};
use rwsm_runtime::{child, paths, qemu, service_port, shell};

const TRAY_CLASS: &str = "RWSM.Runtime.Tray";
const QEMU: &str = "qemu-system-x86_64.exe";
const SECOND: Duration = Duration::from_secs(1);

pub fn start() {
    thread::spawn(|| message_window(TRAY_CLASS, 0, on_tray, |window| { add_tray_icon(window); }));
    // A top-level window: only those are asked when Windows shuts down. Early, while the network is still up.
    thread::spawn(|| {
        unsafe { SetProcessShutdownParameters(0x3FF, 0); }
        message_window("RwsmSessionWatcher", WS_POPUP, on_session, |_| {})
    });
    // The moment QEMU shows a window, so that macOS's screen never flashes up; the check now and then is
    // for one that slipped through.
    thread::spawn(|| unsafe {
        SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, null_mut(), Some(on_new_window), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        run_messages();
    });
    crate::every(Duration::from_millis(400), || {
        for (pid, name) in service_port::processes() { if name.eq_ignore_ascii_case(QEMU) { windows_of(pid).into_iter().for_each(park); } }
    });
}

fn run_messages() {
    unsafe {
        let mut message = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 { TranslateMessage(&message); DispatchMessageW(&message); }
    }
}

type Procedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn message_window(class: &str, style: u32, procedure: Procedure, made: impl FnOnce(HWND)) {
    unsafe {
        let (name, instance) = (wide(class), GetModuleHandleW(null()));
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: name.as_ptr(), ..Default::default() });
        let window = CreateWindowExW(WS_EX_TOOLWINDOW, name.as_ptr(), wide("RWSM").as_ptr(), style, 0, 0, 0, 0, null_mut(), null_mut(), instance, null());
        if !window.is_null() { made(window); }
    }
    run_messages();
}

// ---- the icon next to the clock

const TRAY: u32 = WM_APP + 1;

fn tray_icon(window: HWND) -> NOTIFYICONDATAW { NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() } }

fn add_tray_icon(window: HWND) {
    let mut icon = tray_icon(window);
    (icon.uFlags, icon.uCallbackMessage) = (NIF_MESSAGE | NIF_ICON | NIF_TIP, TRAY);
    let tip = wide("RWSM — Mac apps on Windows");
    icon.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe {
        icon.hIcon = LoadIconW(GetModuleHandleW(null()), 1 as _);
        if icon.hIcon.is_null() { icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION); }
        Shell_NotifyIconW(NIM_ADD, &icon);
    }
}

unsafe extern "system" fn on_tray(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    static TASKBAR_MADE: OnceLock<u32> = OnceLock::new();
    // Explorer restarted and forgot the icon.
    if message == *TASKBAR_MADE.get_or_init(|| unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) }) { add_tray_icon(window); return 0; }
    match (message, l as u32) {
        (TRAY, WM_LBUTTONDBLCLK) => open_manager(),
        (TRAY, WM_RBUTTONUP | WM_CONTEXTMENU) => match unsafe { tray_menu(window) } {
            1 => open_manager(),
            2 => { thread::spawn(|| if !service().setup.busy() { let _ = service().stop_macos(); }); }
            3 => { thread::spawn(quit); }
            _ => {}
        },
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    0
}

unsafe fn tray_menu(window: HWND) -> i32 {
    unsafe {
        let menu = CreatePopupMenu();
        for (id, text) in [(1, "Open RWSM"), (2, "Stop macOS"), (0, ""), (3, "Quit RWSM completely")] {
            AppendMenuW(menu, if id == 0 { MF_SEPARATOR } else { MF_STRING }, id, wide(text).as_ptr());
        }
        let mut at = POINT::default();
        GetCursorPos(&mut at);
        SetForegroundWindow(window);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, 0, window, null());
        DestroyMenu(menu);
        PostMessageW(window, WM_NULL, 0, 0);
        chosen
    }
}

/// Shuts macOS down when it can. During setup only RWSM's own programs are ended: the installer, what was
/// downloaded and the disk stay for the next time.
pub fn quit() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Relaxed) { return; }
    let s = service();
    if !s.setup.busy() { let _ = s.stop_macos(); }
    child::stop_all();
    // A macOS an earlier service started isn't one of its programs. Its own control socket ends the right one.
    if s.runtime.pid() != 0 { let _ = s.runtime.qmp().execute(r#"{"execute":"quit"}"#, 3 * SECOND); }
    for pid in managers() {
        unsafe {
            let Some(process) = Handle::new(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid)) else { continue };
            for window in windows_of(pid) { PostMessageW(window, WM_CLOSE, 0, 0); }
            if WaitForSingleObject(process.0, 3000) == WAIT_TIMEOUT { TerminateProcess(process.0, 0); }
        }
    }
    unsafe { Shell_NotifyIconW(NIM_DELETE, &tray_icon(FindWindowW(wide(TRAY_CLASS).as_ptr(), null()))); }
    std::process::exit(0);
}

/// The running RWSM windows of this installation.
pub fn managers() -> Vec<u32> {
    let manager = win::exe_dir().join("RwsmManager.exe");
    service_port::processes().into_iter().filter(|(pid, name)| name.eq_ignore_ascii_case("RwsmManager.exe") && qemu::process_runs(*pid, &manager))
        .map(|(pid, _)| pid).collect()
}

// ---- Windows shuts down

/// macOS is shut down first: ended in the middle of its work, its next start checks the disk for minutes.
unsafe extern "system" fn on_session(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => {
            unsafe { ShutdownBlockReasonCreate(window, wide("Closing your Mac apps safely").as_ptr()); }
            1
        }
        WM_ENDSESSION => {
            let s = service();
            let state = s.runtime.status().state;
            if w != 0 && [State::Running, State::Paused].contains(&state) {
                if state == State::Paused { let _ = s.runtime.resume(); sleep(Duration::from_millis(1500)); }
                s.streamer.quick("sync; sudo shutdown -h now", 8);
                for _ in 0..90 { if s.runtime.pid() == 0 { break; } sleep(SECOND / 2); }
            }
            unsafe { ShutdownBlockReasonDestroy(window); }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

// ---- QEMU's windows

fn windows_of(pid: u32) -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, found: LPARAM) -> i32 {
        let (pid, windows) = unsafe { &mut *(found as *mut (u32, Vec<HWND>)) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, &mut owner); }
        if owner == *pid { windows.push(window); }
        1
    }
    let mut found = (pid, Vec::new());
    unsafe { EnumWindows(Some(add), &raw mut found as LPARAM); }
    found.1
}

/// Off the screen, the taskbar and Alt+Tab, and clicks go through. Not hidden: reims-vgpu would then stop
/// drawing and macOS's screen would freeze.
fn park(window: HWND) {
    unsafe {
        let mut class = [0; 64];
        GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
        if ["IME", "MSCTFIME UI"].contains(&win::from_wide(&class).as_str()) { return; }
        let mut at = RECT::default();
        GetWindowRect(window, &mut at);
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        if style & WS_EX_TOOLWINDOW != 0 && at.left <= -30000 { return; }
        SetWindowLongPtrW(window, GWL_EXSTYLE, ((style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) & !WS_EX_APPWINDOW) as isize);
        SetWindowPos(window, HWND_BOTTOM, -32000, -32000, at.right - at.left, at.bottom - at.top, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED);
    }
}

unsafe extern "system" fn on_new_window(_: HWINEVENTHOOK, _: u32, window: HWND, object: i32, _: i32, _: u32, _: u32) {
    unsafe {
        if object != OBJID_WINDOW || window.is_null() || GetAncestor(window, GA_ROOT) != window { return; }
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let Some(process) = Handle::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)) else { return };
        let (mut name, mut length) = ([0; 1024], 1024);
        if QueryFullProcessImageNameW(process.0, 0, name.as_mut_ptr(), &mut length) == 0 { return; }
        if win::from_wide(&name).to_lowercase().ends_with(QEMU) { park(window); }
    }
}

// ---- the file dialogs of RWSM's window

/// Asks for a file, or a folder when there are no `kinds` (each a name and its endings). None when the
/// user chose nothing.
pub fn pick(title: &str, kinds: &[(&str, &str)]) -> Option<PathBuf> {
    let owner = win::manager_window() as usize;   // a pointer can't go to another thread
    shell::on_sta(|| unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let texts: Vec<(HSTRING, HSTRING)> = kinds.iter().map(|(name, endings)| ((*name).into(), (*endings).into())).collect();
        let filters: Vec<COMDLG_FILTERSPEC> = texts.iter()
            .map(|(name, endings)| COMDLG_FILTERSPEC { pszName: windows::core::PCWSTR(name.as_ptr()), pszSpec: windows::core::PCWSTR(endings.as_ptr()) }).collect();
        if !filters.is_empty() { dialog.SetFileTypes(&filters).ok()?; }
        let what = if kinds.is_empty() { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST };
        dialog.SetOptions(what | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        if owner != 0 { SetForegroundWindow(owner as HWND); }
        dialog.Show(Some(windows::Win32::Foundation::HWND(owner as _))).ok()?;
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let chosen = win::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Some(chosen.into())
    })
}

// ---- settings of Windows

/// Settings > Mac app size: a percentage, or "auto" for Windows' own scale to the nearest 25 %.
pub fn ui_scale_setting(s: &Service) -> String {
    let saved = std::fs::read_to_string(paths::config(&s.root, "ui-scale")).unwrap_or_default();
    Some(saved.trim()).filter(|v| !v.is_empty()).unwrap_or("auto").into()
}

/// Windows' scale in percent.
pub fn windows_scale() -> u32 { (unsafe { GetDpiForSystem() } * 100 + 48) / 96 }

pub fn apply_ui_scale(s: &Service) {
    let percent = ui_scale_setting(s).parse().ok().filter(|p| (100..=300).contains(p));
    let nearest = || ((windows_scale() + 12) / 25 * 25).max(100);
    s.compositor.set_scale(percent.unwrap_or_else(nearest) as f32 / 100.0);
}

/// Settings > Start with Windows. Another program's entry of this name is left alone.
pub fn start_with_windows(on: bool) -> bool {
    const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    let own = format!("\"{}\" --background", win::exe_dir().join("rwsmlaunch.exe").display());
    if on { return win::set_user_reg_string(RUN, "RWSM", &own); }
    if !win::reg_string(HKEY_CURRENT_USER, RUN, "RWSM").is_some_and(|v| v.eq_ignore_ascii_case(&own)) { return true; }
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide("RWSM").as_ptr()) == 0 }
}
