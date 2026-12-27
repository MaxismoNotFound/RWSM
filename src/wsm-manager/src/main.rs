//! WSM Manager: WSM's window. Setup, the app library and settings, in native Win32 controls.
//! Starts wsmd.exe when needed and talks to it on 127.0.0.1:17421; everything it does happens there.
//! Never shows virtualization vocabulary to the user.
#![windows_subsystem = "windows"]

mod api;
mod bridge;
mod draw;
mod i18n;
mod library;
mod settings;
mod setup;
mod ui;

use draw::rect;
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_LEFT, VK_RETURN};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Id {
    None,
    // Library
    LibTitle, LibCount, Status, StatusAction, Language, Install, OpenSettings, Shelf, SysTitle, SysClose, SysGrid,
    // Settings
    Nav(usize), SetTitle, About, PageTitle, PageSub, CloseSettings,
    AutoStart, AutoStartOn, MenuFolder, MenuFolderOn, Idle, IdleNote, IdleOn, Scale, ScaleNote, ScaleBox,
    RtVersion, RtState, RtToggle, RtStop, RtMem,
    Storage, StorageNote, FreeSpace, Build27, Build27Note, Build27License, Build27Link, Build27Go,
    Switch, SwitchNote, SwitchGo, Apps27, Apps27Note, Apps27Go, Remove26, Remove26Note, Remove26Go, Repair, RepairGo,
    Desktop, DesktopOn, OpenDesktop, OpenDesktopGo,
    Resources, ResourcesNote, MemoryLabel, MemoryBox, CpuLabel, CpuBox, ResourcesGo,
    Display, DisplayNote, DisplayOverride, RatioLabel, RatioBox, SizeLabel, SizeBox, DisplayGo,
    Graphics, GraphicsNote, GraphicsHint, GraphicsGo,
    Usb, UsbNote, UsbRefresh, UsbState, UsbName(usize), UsbGo(usize), Drives, OpenShared,
    Password, PasswordBox, PasswordShow, PasswordChange, NewLabel, NewBox, ConfirmLabel, ConfirmBox, PasswordRules, PasswordSave, PasswordMessage,
    Update, UpdateNote, UpdateGo, UpdateAuto, UpdateAutoOn, Report, ReportGo,
    // Setup
    SetupLanguage, StepName(usize), Next, Back, Again, Choice(usize),
    ChooseStorage, DefaultStorage, ChooseInstaller, OpenExisting, License, SetupError, Percent, RingTitle, Phase(usize), Detail, SaveReport,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View { Library, SystemApps, Settings, Setup }

/// The connection to wsmd is retried this often, two seconds apart, before WSM says it has none.
const CONNECT_TRIES: u32 = 30;

thread_local! {
    static VIEW: Cell<View> = const { Cell::new(View::Library) };
    static LAST_FOCUS: Cell<HWND> = const { Cell::new(null_mut()) };
}

pub fn view() -> View { VIEW.get() }

pub fn go(view: View) {
    let from = VIEW.replace(view);
    if from == View::Settings && view != View::Settings { settings::closed(); }
    match view {
        View::Setup => setup::start(),
        View::Settings => settings::opened(),
        View::Library if from == View::Setup => library::start(),
        _ => {}
    }
    layout();
    ui::focus(match (view, from) {
        (View::Library, View::Settings) => Id::OpenSettings,
        (View::Library, _) => Id::Shelf,
        (View::SystemApps, _) => Id::SysGrid,
        (View::Settings, _) => Id::CloseSettings,
        (View::Setup, _) => Id::Next,
    });
}

pub fn layout() {
    ui::layout_started();
    let mut c = rect(0, 0, 0, 0);
    unsafe { GetClientRect(ui::main_window(), &mut c) };
    if c.right == 0 { return; }   // minimized
    let v = view();
    library::layout(&c, v == View::Library, v == View::SystemApps);
    settings::layout(&c, v == View::Settings);
    setup::layout(&c, v == View::Setup);
    ui::place_toast(false);
}

pub fn on_command(id: Id, code: u32) {
    if matches!(id, Id::Language | Id::SetupLanguage) {
        if code == CBN_SELCHANGE { pick_language(&ui::chosen(id)); }
        return;
    }
    if code == CBN_SELCHANGE { settings::on_change(id); return; }
    if code != BN_CLICKED { return; }
    library::on_click(id);
    settings::on_click(id);
    setup::on_click(id);
}

/// Every language, in its own name.
pub fn fill_languages(id: Id) {
    let all: Vec<_> = i18n::LANGS.iter().map(|(code, name)| (code.to_string(), name.to_string())).collect();
    ui::set_choices(id, &all, i18n::LANGS[i18n::locale()].0);
}

fn pick_language(code: &str) {
    i18n::set_locale(i18n::choose(code, &[]));
    let value = ui::wide(code);
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, ui::wide("Software\\WSM").as_ptr(), ui::wide("Language").as_ptr(), REG_SZ,
                        value.as_ptr() as _, (value.len() * 2) as u32);
    }
    for id in [Id::Language, Id::SetupLanguage] { ui::choose(id, code); }
    ui::retranslate();
    settings::language_changed();
    library::render();
}

fn saved_language() -> String {
    let (mut buf, mut bytes) = ([0u16; 32], 64u32);
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, ui::wide("Software\\WSM").as_ptr(), ui::wide("Language").as_ptr(), RRF_RT_REG_SZ, null_mut(),
                     buf.as_mut_ptr() as _, &mut bytes);
    }
    String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()
}

fn windows_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len, mut buf) = (0, 512u32, [0u16; 512]);
    let ok = unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buf.as_mut_ptr(), &mut len) };
    if ok == 0 { return Vec::new(); }
    String::from_utf16_lossy(&buf).split('\0').filter(|s| !s.is_empty()).map(String::from).collect()
}

fn message(owner: HWND, text: &str, extra: u32) {
    unsafe { MessageBoxW(owner, ui::wide(text).as_ptr(), ui::wide("WSM").as_ptr(), MB_OK | MB_ICONWARNING | extra) };
}

/// False only when wsmd can't run because another program holds its port; the user has been told.
fn ensure_wsmd_running() -> bool {
    use std::os::windows::process::CommandExt;
    if bridge::service_listening() { return true; }
    let Some(bin) = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())) else { return true };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = std::process::Command::new(bin.join("wsmd.exe")).current_dir(&bin).creation_flags(CREATE_NO_WINDOW).spawn() else { return true };
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(80));
        let exited = matches!(child.try_wait(), Ok(Some(_)));
        if bridge::service_listening() { return true; }
        if exited {
            if let Some(conflict) = bridge::port_conflict() {
                message(null_mut(), &conflict, MB_SETFOREGROUND);
                return false;
            }
            return true;
        }
    }
    true
}

/// wsmd may still be starting (or was just restarted): try for a minute, then say so once.
fn connect() {
    ui::task(|| {
        for n in 0..CONNECT_TRIES {
            if api::get("/api/health").is_some() { return true; }
            if n == 0 { ensure_wsmd_running(); }
            std::thread::sleep(Duration::from_secs(2));
        }
        false
    }, |connected| {
        if connected {
            let ready = bridge::root().join("runtime\\config\\runtime-ready.json").exists();
            if !ready { go(View::Setup); return; }
            library::start();
            if std::env::args().any(|a| a == "--settings") { go(View::Settings); }
        } else {
            let what = "WSM's service didn't answer, so its window has nothing to show.";
            bridge::log_error(what);
            message(ui::main_window(), &format!("{what}\n\nRestart Windows and start WSM again. If that doesn't help, send WSM's diagnostics (in the tray icon's menu) with a report."), 0);
        }
    });
}

fn escape() {
    if matches!(view(), View::Settings | View::SystemApps) { go(View::Library); }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        ui::WM_CALL => { ui::run_call(lp); 0 }
        ui::WM_LAYOUT => { layout(); 0 }
        WM_SIZE => { layout(); 0 }
        WM_TIMER => { ui::on_timer(wp); 0 }
        WM_COMMAND if wp & 0xffff == IDCANCEL as usize => { escape(); 0 }
        WM_ERASEBKGND => {
            let mut r = rect(0, 0, 0, 0);
            GetClientRect(hwnd, &mut r);
            draw::fill(wp as HDC, &r, ui::pal().bg);
            1
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lp as *mut MINMAXINFO);
            // Never more than the screen has.
            info.ptMinTrackSize.x = ui::dp(960).min(info.ptMaxSize.x);
            info.ptMinTrackSize.y = ui::dp(640).min(info.ptMaxSize.y);
            0
        }
        WM_DPICHANGED => {
            let r = &*(lp as *const RECT);
            ui::set_dpi((wp & 0xffff) as i32);
            library::resized();
            SetWindowPos(hwnd, null_mut(), r.left, r.top, draw::width(r), draw::height(r), SWP_NOZORDER | SWP_NOACTIVATE);
            ui::ask_layout();
            0
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => { ui::apply_theme(); 0 }
        // The keyboard goes back to the control it was on: without it a screen reader (NVDA) found
        // nothing to read after switching back to WSM (#187).
        WM_ACTIVATE => {
            if wp & 0xffff == WA_INACTIVE as usize { LAST_FOCUS.set(GetFocus()); }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_SETFOCUS => {
            let last = LAST_FOCUS.get();
            if IsChild(hwnd, last) != 0 && IsWindowVisible(last) != 0 { SetFocus(last); }
            else { SendMessageW(hwnd, WM_NEXTDLGCTL, 0, 0); }
            0
        }
        WM_NEXTDLGCTL => {
            let next = GetNextDlgTabItem(hwnd, GetFocus(), 0);
            if !next.is_null() { SetFocus(next); }
            0
        }
        WM_DROPFILES => {
            let drop = wp as HDROP;
            for i in 0..DragQueryFileW(drop, u32::MAX, null_mut(), 0) {
                let mut path = vec![0u16; DragQueryFileW(drop, i, null_mut(), 0) as usize + 1];
                let n = DragQueryFileW(drop, i, path.as_mut_ptr(), path.len() as u32);
                if view() != View::Setup { library::install_file(String::from_utf16_lossy(&path[..n as usize])); }
            }
            DragFinish(drop);
            0
        }
        WM_DESTROY => { PostQuitMessage(0); 0 }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Keys and wheel turns that a dialog's own handling would get wrong.
fn before_dispatch(msg: &mut MSG) -> bool {
    unsafe {
        match msg.message {
            // Enter opens the picked app, or presses the button that has the focus.
            WM_KEYDOWN if msg.wParam == VK_RETURN as usize => {
                match ui::id_of(msg.hwnd) {
                    Id::None => false,
                    Id::Shelf | Id::SysGrid => true,
                    id => {
                        if SendMessageW(msg.hwnd, WM_GETDLGCODE, 0, 0) as u32 & DLGC_BUTTON != 0 { SendMessageW(msg.hwnd, BM_CLICK, 0, 0); return true; }
                        if matches!(id, Id::NewBox | Id::ConfirmBox) { settings::on_click(Id::PasswordSave); }
                        true
                    }
                }
            }
            WM_SYSKEYDOWN if msg.wParam == VK_LEFT as usize => { escape(); false }
            // The wheel scrolls the page, not the drop-down that happens to be under it.
            WM_MOUSEWHEEL if ui::is_closed_combo(msg.hwnd) => { msg.hwnd = GetParent(msg.hwnd); false }
            _ => false,
        }
    }
}

fn main() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if !ensure_wsmd_running() { std::process::exit(1); }
    i18n::set_locale(i18n::choose(&saved_language(), &windows_languages()));
    draw::startup();
    ui::register_classes();
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = ui::wide("WsmNativeManagerWindow");   // wsmd looks for this window by its class, to own its file dialogs
        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(main_proc);
        wc.hInstance = instance;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.lpszClassName = class.as_ptr();
        wc.hIcon = LoadIconW(instance, 1 as _);
        wc.hIconSm = LoadImageW(instance, 1 as _, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0) as HICON;
        RegisterClassExW(&wc);

        ui::set_dpi(GetDpiForSystem() as i32);
        let mut area = rect(0, 0, 0, 0);
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area as *mut _ as _, 0);
        let r = draw::center(&area, ui::dp(1280).min(draw::width(&area)), ui::dp(820).min(draw::height(&area)));
        let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, class.as_ptr(), ui::wide("WSM").as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                                   r.left, r.top, draw::width(&r), draw::height(&r), null_mut(), null_mut(), instance, null());
        if hwnd.is_null() { std::process::exit(1); }
        ui::attach(hwnd);
        ui::set_dpi(GetDpiForWindow(hwnd) as i32);
        library::create();
        settings::create();
        setup::create();
        ui::apply_theme();
        DragAcceptFiles(hwnd, 1);
        layout();
        let mut si: windows_sys::Win32::System::Threading::STARTUPINFOW = std::mem::zeroed();
        windows_sys::Win32::System::Threading::GetStartupInfoW(&mut si);
        const STARTF_USESHOWWINDOW: u32 = 1;
        ShowWindow(hwnd, if si.dwFlags & STARTF_USESHOWWINDOW != 0 { si.wShowWindow as i32 } else { SW_SHOWNORMAL });
        ui::focus(Id::Shelf);
        connect();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let direct = before_dispatch(&mut msg);
            if direct && msg.message == WM_KEYDOWN && !matches!(ui::id_of(msg.hwnd), Id::Shelf | Id::SysGrid) { continue; }
            if direct || IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
