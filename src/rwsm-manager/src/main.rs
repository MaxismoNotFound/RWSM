//! RWSM's window: setup, the app library and settings, in WinUI 3 controls.
//! Starts rwsmd.exe when needed and talks to it on 127.0.0.1:17421; everything it does happens there.
//! Never shows virtualization vocabulary to the user.
#![windows_subsystem = "windows"]

mod edit;
mod folders;
mod i18n;
mod library;
mod settings;
mod setup;
mod ui;

use i18n::tr;
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::time::Duration;
use ui::Tone;
use rwsm_runtime::{api, log, paths, service_port};
use windows_reactor::*;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// rwsmd finds this window by its title (and WinUI's class), to own its file dialogs: src/rwsm-runtime/src/win.rs.
const TITLE: &str = "RWSM";

/// The connection to rwsmd is retried this often, two seconds apart, before RWSM says it has none.
const CONNECT_TRIES: u32 = 30;

// Timer keys (10 on are the library's, 100 on settings', 200 on setup's, 1000 on the apps being opened).
const TOAST: usize = 1;
const FOCUS: usize = 2;
const ANSWER: usize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page { Library, Settings, Setup }

pub type Cx<'a> = ComponentContext<'a, App>;
pub type Vx = ViewContext<App>;
type Do = Box<dyn FnOnce(&mut App, &Cx) + Send>;

/// Everything that happens (a click, an answer from rwsmd, a timer) is a function that changes the
/// App; the window is then shown again from it.
pub struct Msg(Do);
impl Msg {
    pub fn new(f: impl FnOnce(&mut App, &Cx) + Send + 'static) -> Msg { Msg(Box::new(f)) }
}

struct Ask { text: String, yes: Option<Do> }

pub struct App {
    pub page: Page,
    pub lib: library::State,
    pub set: settings::State,
    pub setup: setup::State,
    /// The control a page starts at (in the library: the way to Settings).
    pub focus: ElementRef,
    /// The window's, now.
    pub width: f64,
    pub height: f64,
    screen: (f64, f64),
    toast: Option<(String, Tone)>,
    toasts: usize,
    ask: Option<Ask>,
    /// A newer RWSM found when the window opened, as rwsmd told it.
    pub offer: Option<serde_json::Value>,
    /// The window is up: a failed start still reports its error.
    shown: bool,
    timers: HashMap<usize, ComponentTimer>,
}

// ---------- what pages do ----------
pub fn on<F>(cx: &Vx, f: F) -> Callback<()>
where F: Fn(&mut App, &Cx) + Clone + Send + 'static {
    cx.callback(move |()| Msg::new(f.clone()))
}

pub fn on_value<T, F>(cx: &Vx, f: F) -> Callback<T>
where T: Send + 'static, F: Fn(&mut App, &Cx, T) + Clone + Send + 'static {
    cx.callback(move |v| { let f = f.clone(); Msg::new(move |a, c| f(a, c, v)) })
}

pub fn on_text<F>(cx: &Vx, f: F) -> Callback<Rc<str>>
where F: Fn(&mut App, String) + Clone + Send + 'static {
    cx.callback(move |v: Rc<str>| { let (f, v) = (f.clone(), v.to_string()); Msg::new(move |a, _| f(a, v)) })
}

/// Runs `work` on another thread, then `done` with its answer here.
pub fn task<T: Send + 'static>(cx: &Cx, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut App, &Cx, T) + Send + 'static) {
    cx.spawn_background(move |_| { let r = work(); Msg::new(move |a, c| done(a, c, r)) });
}

impl App {
    /// Runs `f` once, later. The same key again replaces the one that waits.
    pub fn after(&mut self, cx: &Cx, key: usize, ms: u64, f: impl FnOnce(&mut App, &Cx) + Send + 'static) {
        let t = cx.set_timeout(Duration::from_millis(ms), Msg::new(move |a, c| { a.timers.remove(&key); f(a, c) }));
        self.timers.insert(key, t);
    }
    pub fn cancel(&mut self, key: usize) { self.timers.remove(&key); }

    /// A short message at the bottom.
    pub fn toast(&mut self, cx: &Cx, text: &str, tone: Tone) {
        self.toasts += 1;
        self.toast = Some((text.into(), tone));
        self.after(cx, TOAST, if tone == Tone::Bad { 7000 } else { 4200 }, |a, _| a.toast = None);
    }

    /// Asks first. A text up to an empty line is the question, what follows explains it.
    pub fn ask(&mut self, text: impl Into<String>, yes: impl FnOnce(&mut App, &Cx) + Send + 'static) {
        self.ask = Some(Ask { text: text.into(), yes: Some(Box::new(yes)) });
    }
    /// The same dialog with nothing to choose.
    pub fn tell(&mut self, text: impl Into<String>) { self.ask = Some(Ask { text: text.into(), yes: None }); }

    pub fn go(&mut self, cx: &Cx, page: Page) {
        let from = std::mem::replace(&mut self.page, page);
        (self.lib.open, self.lib.press, self.lib.edit.on) = (None, None, false);
        if from == Page::Settings && page != Page::Settings { settings::closed(self); }
        match page {
            Page::Setup => setup::start(self, cx),
            Page::Settings => settings::opened(self, cx),
            Page::Library if from == Page::Setup => library::start(self, cx),
            _ => {}
        }
        let gear = from == Page::Settings;
        self.focus_page(cx, move |a| if gear || matches!(a.page, Page::Settings | Page::Setup) { a.focus.clone() } else { a.lib.tile(0) });
    }

    /// Once the page is there, so the keyboard and screen readers start on it.
    pub fn focus_page(&mut self, cx: &Cx, first: impl FnOnce(&App) -> ElementRef + Send + 'static) {
        self.after(cx, FOCUS, 50, |a, _| { _ = first(a).request_focus(); });
    }

    fn back(&mut self, cx: &Cx) { if self.has_back() { self.go(cx, Page::Library); } }
    fn has_back(&self) -> bool { self.page == Page::Settings }

    pub fn pick_language(&mut self, code: &str) {
        i18n::set_locale(i18n::choose(code, &[]));
        let value = wide(code);
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, wide("Software\\RWSM").as_ptr(), wide("Language").as_ptr(), REG_SZ,
                            value.as_ptr() as _, (value.len() * 2) as u32);
        }
    }
}

/// Every language, in its own name.
pub fn languages(cx: &Vx) -> ComboBox {
    let all: Vec<_> = i18n::LANGS.iter().map(|(code, name)| (code.to_string(), name.to_string())).collect();
    ui::choose(cx, "Language", &all, i18n::LANGS[i18n::locale()].0, |a, _, code| a.pick_language(&code))
}

impl Component for App {
    type Input = ();
    type Message = Msg;

    fn create(_: &(), cx: &Cx) -> App {
        // The icon in this program: a window of WinUI has none by itself.
        _ = cx.run_window(|w| unsafe {
            let (hwnd, module) = (w.as_raw() as HWND, GetModuleHandleW(null()));
            for (kind, x, y) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
                let icon = LoadImageW(module, 1 as _, IMAGE_ICON, GetSystemMetrics(x), GetSystemMetrics(y), 0);
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
            }
            Msg::new(|a, _| a.shown = true)
        });
        let app = App {
            page: Page::Library, lib: Default::default(), set: Default::default(), setup: Default::default(), focus: ElementRef::new(),
            width: screen().0.min(1280.0), height: screen().1.min(820.0), screen: screen(), toast: None, toasts: 0, ask: None, offer: None, shown: false, timers: HashMap::new(),
        };
        connect(cx);
        app
    }

    fn update(&mut self, m: Msg, cx: &Cx) { (m.0)(self, cx) }

    fn view(&self, _: &(), cx: &mut Vx) -> View {
        let (w, h) = self.screen;
        cx.window_title(TITLE);
        cx.window_visuals(WindowVisuals::new().backdrop(SystemBackdrop::Mica).client_size(w.min(1280.0), h.min(820.0))
            .constraints(WindowConstraints { min_width: Some(w.min(960.0)), min_height: Some(h.min(640.0)), ..Default::default() }));
        cx.on_window_size(on_value(cx, |a, _, size: WindowSize| (a.width, a.height) = (size.width, size.height)));
        let content = match self.page {
            Page::Library => library::shelf(self, cx),
            Page::Settings => settings::view(self, cx),
            Page::Setup => setup::view(self, cx),
        };
        let mut parts = vec![
            keyed("title", TitleBar::new().title(TITLE).is_back_button_visible(self.has_back()).on_back_requested(on(cx, App::back))),
            keyed(format!("{:?}", self.page), Border::new().grid_row(1).content(content)),
        ];
        if let Some((text, tone)) = &self.toast {
            let severity = match tone { Tone::Ok => InfoBarSeverity::Success, Tone::Bad => InfoBarSeverity::Error, _ => InfoBarSeverity::Informational };
            // A new bar each time: screen readers read a bar out when it opens.
            parts.push(keyed(format!("toast{}", self.toasts), Border::new().grid_row(1).max_width(620.0).margin(24.0).background(ThemeBrush::SolidBackground).corner_radius(4.0)
                .vertical_alignment(VerticalAlignment::Bottom).horizontal_alignment(HorizontalAlignment::Center)
                .content(InfoBar::new().severity(severity).message(tr(text)).is_open(true).on_closed(on(cx, |a, _| a.toast = None)))));
        }
        let (keys, back, folder) = (cx.sender(), self.has_back(), self.lib.open.is_some());
        let editing = self.lib.edit.on;
        let root = Border::new().background(Color::transparent())
            .on_preview_key_down(RoutedCallback::new(move |k: KeyEventInfo| {
                if folder { return k.key == VirtualKey::ESCAPE && keys.send(Msg::new(folders::close)); }
                if editing { return k.key == VirtualKey::ESCAPE && keys.send(Msg::new(edit::toggle)); }
                let hit = back && (k.key == VirtualKey::ESCAPE || k.key == VirtualKey::LEFT && k.modifiers.contains(InputModifiers::ALT));
                hit && keys.send(Msg::new(App::back))
            }))
            .drop_policy(DragDropPolicy::new().storage_items((self.page != Page::Setup).then(|| DragDropAction::new(DragDropOperation::Copy).caption(tr("Drop to install")))))
            .on_drop(on_value(cx, |a, c, data| if let DroppedData::StorageItems(files) = data {
                for f in files { if a.page != Page::Setup { library::install_file(c, f.path); } }
            }))
            .content(Grid::new().rows([GridLength::Auto, GridLength::STAR]).keyed_children(parts));
        // One dialog at a time: a question goes before the update's offer.
        let Some(ask) = &self.ask else {
            return match &self.offer { Some(u) => root.content_dialog(settings::offer_dialog(u, cx)).into(), None => root.into() };
        };
        let text = tr(&ask.text);
        let (question, about) = text.split_once("\n\n").unwrap_or((&text, ""));
        let mut dialog = ContentDialog::new().title(question).content(ui::text(about)).is_open(true);
        dialog = if ask.yes.is_none() { dialog.close_button_text(tr("OK")) }
            else { dialog.primary_button_text(tr("OK")).default_button(ContentDialogButton::Primary).close_button_text(tr("Cancel")) };
        root.content_dialog(dialog.on_closed(on_value(cx, |a, c, r| {
            // Later: this dialog has to go before the answer can ask something else.
            if let (ContentDialogResult::Primary, Some(yes)) = (r, a.ask.take().and_then(|a| a.yes)) { a.after(c, ANSWER, 50, yes); }
        })))
    }
}

/// rwsmd may still be starting (or was just restarted): try for a minute, then say so once.
fn connect(cx: &Cx) {
    task(cx, || {
        for n in 0..CONNECT_TRIES {
            if api::get("/api/health").is_some() { return true; }
            if n == 0 { ensure_rwsmd_running(); }
            std::thread::sleep(Duration::from_secs(2));
        }
        false
    }, |a, cx, connected| {
        if connected {
            settings::check_at_start(cx);
            let ready = paths::root().join("runtime\\config\\runtime-ready.json").exists();
            if !ready { a.go(cx, Page::Setup); return; }
            library::start(a, cx);
            if std::env::args().any(|a| a == "--settings") { a.go(cx, Page::Settings); }
        } else {
            let what = "RWSM's service didn't answer, so its window has nothing to show.";
            log_error(what);
            a.tell(format!("{what}\n\nRestart Windows and start RWSM again. If that doesn't help, send RWSM's diagnostics (in the tray icon's menu) with a report."));
        }
    });
}

/// False only when rwsmd can't run because another program holds its port; the user has been told.
fn ensure_rwsmd_running() -> bool {
    use std::os::windows::process::CommandExt;
    if service_port::service_listening() { return true; }
    let Some(bin) = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())) else { return true };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = std::process::Command::new(bin.join("rwsmd.exe")).current_dir(&bin).creation_flags(CREATE_NO_WINDOW).spawn() else { return true };
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(80));
        let exited = matches!(child.try_wait(), Ok(Some(_)));
        if service_port::service_listening() { return true; }
        if exited {
            if let Some(conflict) = service_port::port_conflict() {
                unsafe { MessageBoxW(null_mut(), wide(&conflict).as_ptr(), wide(TITLE).as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND) };
                return false;
            }
            return true;
        }
    }
    true
}

fn log_error(text: &str) { log::event(paths::root(), log::Level::Error, "window", text); }

pub fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

/// The space for the window on this screen, in WinUI's units.
fn screen() -> (f64, f64) {
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: 1280, bottom: 820 };
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut _ as _, 0);
        let scale = GetDpiForSystem() as f64 / 96.0;
        ((r.right - r.left) as f64 / scale - 16.0, (r.bottom - r.top) as f64 / scale - 16.0)
    }
}

fn saved_language() -> String {
    let (mut buf, mut bytes) = ([0u16; 32], 64u32);
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide("Software\\RWSM").as_ptr(), wide("Language").as_ptr(), RRF_RT_REG_SZ, null_mut(),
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

/// The window closed: end here. WinUI's own way out crashes (0x80000003), or never ends if a dialog was open.
impl Drop for App {
    fn drop(&mut self) { if self.shown { std::process::exit(0); } }
}

fn main() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if !ensure_rwsmd_running() { std::process::exit(1); }
    i18n::set_locale(i18n::choose(&saved_language(), &windows_languages()));
    if let Err(e) = windows_reactor::App::run_component::<App>(()) {
        log_error(&format!("RWSM's window couldn't open: {e}"));
        unsafe { MessageBoxW(null_mut(), wide(&format!("RWSM's window couldn't open.\n\n{e}")).as_ptr(), wide(TITLE).as_ptr(), MB_OK | MB_ICONERROR) };
        std::process::exit(1);
    }
}
