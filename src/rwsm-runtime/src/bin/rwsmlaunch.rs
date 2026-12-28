//! rwsmlaunch.exe: the target of every Mac app's Start menu and Desktop shortcut.
//!
//! A GUI program, so clicking a shortcut never flashes a console. It makes sure RWSM's service is
//! running, asks it to open the app (the service wakes the macOS runtime when it is asleep), and
//! returns. If something goes wrong it says so in a normal Windows dialog.
//!
//!   rwsmlaunch.exe <bundle-id>          open an installed Mac app
//!   rwsmlaunch.exe --install <file>     install a .dmg/.pkg/.zip/.app (Explorer double-click)
//!   rwsmlaunch.exe --background         start the service at sign-in (warms the runtime)
#![windows_subsystem = "windows"]

use serde_json::Value;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command};
use std::ptr::null_mut;
use std::time::Duration;
use windows_sys::core::HRESULT;
use windows_sys::Win32::Foundation::{HWND, LPARAM, S_OK, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use rwsm_runtime::api::{get_within, post_within, Json};
use rwsm_runtime::service_port::{port_conflict, service_listening, SERVICE_EXE};
use rwsm_runtime::win::{exe_dir, wide};

fn ensure_service() -> bool {
    if service_listening() { return true; }
    let dir = exe_dir();
    let Ok(mut rwsmd) = Command::new(dir.join(SERVICE_EXE)).current_dir(&dir).creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS).spawn()
    else { return false };
    for _ in 0..100 {
        let ended = matches!(rwsmd.try_wait(), Ok(Some(_)));
        if service_listening() { return true; }
        if ended { return false; }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn fail(message: &str) -> ! {
    unsafe { MessageBoxW(null_mut(), wide(message).as_ptr(), wide("RWSM").as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND); }
    exit(1)
}

/// Or says why the service isn't there: another program on its port, else `reason`.
fn need_service(reason: &str) {
    if !ensure_service() { fail(&port_conflict().unwrap_or_else(|| reason.into())); }
    // Let the service bring the app's window to the front (the user just clicked its shortcut).
    unsafe { AllowSetForegroundWindow(ASFW_ANY); }
}

fn install_status() -> Option<Value> { get_within("/api/apps/install/status", Duration::from_secs(10)) }

unsafe extern "system" fn on_progress(dialog: HWND, msg: u32, _: WPARAM, _: LPARAM, result: isize) -> HRESULT {
    let msg = msg as i32;
    if msg == TDN_CREATED {
        SendMessageW(dialog, TDM_SET_PROGRESS_BAR_RANGE as u32, 0, 100 << 16);
    } else if msg == TDN_TIMER {
        let Some(status) = install_status() else { return S_OK };
        SendMessageW(dialog, TDM_SET_PROGRESS_BAR_POS as u32, status.n("percent") as usize, 0);
        SendMessageW(dialog, TDM_SET_ELEMENT_TEXT as u32, TDE_CONTENT as usize, wide(status.s("stage")).as_ptr() as isize);
        if status.b("done") {
            *(result as *mut Option<Value>) = Some(status);
            SendMessageW(dialog, TDM_CLICK_BUTTON as u32, IDOK as usize, 0);
        }
    }
    S_OK
}

/// The progress dialog of an install started from Explorer. The service does the work; this polls
/// its status and closes when the app is installed (the app then opens by itself).
fn install(file: &Path) {
    let r = post_within("/api/apps/install", &file.to_string_lossy(), Duration::from_secs(60));
    if r.is_none() { fail("RWSM's service didn't respond."); }
    if !r.ok() { fail(&r.error_or("The app couldn't be installed.")); }

    let mut result: Option<Value> = None;
    let head = wide(format!("Installing {}", file.file_name().unwrap_or_default().to_string_lossy()));
    let (title, content) = (wide("RWSM"), wide("Getting ready"));
    let footer = wide("You can close this window. The app opens when it's ready.");
    unsafe {
        // Looked up, not imported: only version 6 of the common controls has it.
        let library = LoadLibraryW(wide("comctl32.dll").as_ptr());
        type TaskDialog = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> HRESULT;
        match GetProcAddress(library, c"TaskDialogIndirect".as_ptr().cast()) {
            Some(f) => {
                let mut c: TASKDIALOGCONFIG = std::mem::zeroed();
                c.cbSize = size_of_val(&c) as u32;
                c.dwFlags = TDF_SHOW_PROGRESS_BAR | TDF_CALLBACK_TIMER | TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
                c.dwCommonButtons = TDCBF_CLOSE_BUTTON;
                c.pszWindowTitle = title.as_ptr();
                c.pszMainInstruction = head.as_ptr();
                c.pszContent = content.as_ptr();
                c.pszFooter = footer.as_ptr();
                c.pfCallback = Some(on_progress);
                c.lpCallbackData = &raw mut result as isize;
                std::mem::transmute::<_, TaskDialog>(f)(&c, null_mut(), null_mut(), null_mut());
            }
            None => for _ in 0..3600 {
                std::thread::sleep(Duration::from_secs(1));
                result = install_status().filter(|s| s.b("done"));
                if result.is_some() { break; }
            },
        }
    }
    if result.is_some() && !result.ok() { fail(&result.error_or("The app couldn't be installed.")); }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(first) = args.first().map(|a| a.to_string_lossy().into_owned()) else {
        fail("This shortcut doesn't name an app. Remove it and add the app again in RWSM.");
    };
    match first.as_str() {
        "--background" => { ensure_service(); }
        "--install" | "open" => {
            let Some(file) = args.get(1) else { exit(2) };
            need_service("RWSM's service couldn't start.");
            install(Path::new(file));
        }
        id => {
            need_service("The macOS runtime couldn't start. Open RWSM to see what's wrong.");
            let r = post_within("/api/apps/launch", id, Duration::from_secs(60));
            if r.is_none() { fail("The macOS runtime didn't respond. Open RWSM to see what's wrong."); }
            if !r.ok() { fail(&r.error_or("The app couldn't be opened.")); }
        }
    }
}
