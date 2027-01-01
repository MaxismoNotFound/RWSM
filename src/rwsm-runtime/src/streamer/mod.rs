//! Puts each Mac app window on the Windows desktop as a window of its own. macOS runs hidden:
//! - which windows there are comes from a script in macOS, over one long SSH connection (`watch`);
//! - their pixels are cut out of macOS's screen, shared by the engine (`capture`);
//! - what the user does to them goes back as a USB keyboard and tablet (`input`, `actions`). Ctrl is sent
//!   as Command, so Ctrl+C, V and S work as expected.
//!
//! Or, in desktop mode, the whole macOS screen in one window.
mod actions;
mod capture;
mod guest;
pub mod input;
mod pixels;
mod place;
mod watch;

use crate::compositor::{Compositor, Kind, Rect};
use crate::{apps, paths, win};
pub use guest::{appearance_change, appearance_kept, keep_appearance};
use guest::Shell;
use input::Event;
use pixels::Frame;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::{sleep, JoinHandle, Thread};
use std::time::Duration;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
use windows_sys::Win32::UI::WindowsAndMessaging::{AdjustWindowRectEx, SystemParametersInfoW, SPI_GETWORKAREA, WS_OVERLAPPEDWINDOW};

/// The compositor's ids of streamed windows: this and macOS's number.
const BASE: u64 = 1 << 40;
/// RWSM's own strip with an app's menus (File, Edit, View... without the Apple menu), above the focused
/// window while the pointer is there. Cut from macOS's menu bar, so clicks open the real menus.
const BAR: u32 = 0xffff_ff01;
/// Desktop mode's one window.
const DESKTOP: u32 = 0xffff_ff02;
/// The menu bar strip starts this far left of the first menu, clear of its round corner.
const BAR_MARGIN: i32 = 8;
/// macOS's level for pop-up menus.
const POPUP: i32 = 101;

/// The number macOS gives a streamed window. None for the compositor's other windows.
fn wid(id: u64) -> Option<u32> { (id & BASE != 0).then_some(id as u32) }

/// Milliseconds since that time of win::ticks().
fn since(time: u64) -> u64 { win::ticks().saturating_sub(time) }

fn ms(n: u64) { sleep(Duration::from_millis(n)); }

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

/// A window in macOS, in points of its screen.
#[derive(Clone, Default)]
struct Win {
    wid: u32,
    pid: u32,
    layer: i32,
    /// What is shown of it: `raw` without `trim`.
    at: Rect,
    /// As macOS lists it.
    raw: Rect,
    /// See-through margins (left, top, right, bottom): macOS 27 draws a menu in a window far bigger than
    /// the menu, for its shadow. None until the menu's picture has told.
    trim: Option<[i32; 4]>,
    owner: String,
    bundle: String,
    /// The window it is attached to (sheets, popovers, lists), 0 for none. None: macOS didn't say.
    parent: Option<u32>,
    /// When its place last changed in macOS, and its width and its height.
    changed: u64,
    sized: [u64; 2],
    /// Its Windows window is at its macOS place plus this. None: beside the window it belongs to (see `offset`).
    offset: Option<(i32, i32)>,
    /// Its place in macOS's stack; higher is in front.
    z: i32,
    /// The yellow and the green title bar button, in pixels of its picture.
    yellow: (i32, i32),
    green: (i32, i32),
    /// Its Windows window has the app's icon and taskbar place, or is getting them.
    identified: bool,
    /// Window lists in a row without it.
    missing: u32,
    /// A menu opened from RWSM's menu bar, shown under it.
    from_bar: bool,
    /// A list or popover hanging from a window's toolbar, shown as a menu.
    popup: bool,
    /// Its Windows window is.
    minimized: bool,
}

impl Win {
    /// Levels below the Dock's (20) are app windows: normal ones (0), panels (3), modal panels (8, e.g.
    /// password sheets), utility ones (19). Menus (101) and the others come and go.
    fn is_app(&self) -> bool { app_layer(self.layer) }
    fn covers(&self, x: i32, y: i32) -> bool { let r = self.at; x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h }
}
fn app_layer(layer: i32) -> bool { (0..20).contains(&layer) }

/// Whether a window above this place in the stack covers the point.
fn covered<'a>(mut wins: impl Iterator<Item = &'a Win>, z: i32, x: i32, y: i32) -> bool { wins.any(|w| w.z > z && w.covers(x, y)) }

/// A point of the window's title bar that no other window covers.
fn title_point<'a>(w: &Win, wins: impl Iterator<Item = &'a Win> + Clone, screen: (i32, i32)) -> Option<(i32, i32)> {
    let (r, y) = (w.at, w.at.y + 5);   // above Safari's address field, whose list a click would open
    if r.h < 24 || y < 0 || y >= screen.1 { return None; }
    // Clear of the traffic lights and the round corner.
    let along = (r.x + (r.w / 2).min(110)..r.x + r.w - 28).step_by(16);
    std::iter::once(r.x + r.w / 2).chain(along).find(|&x| x >= 0 && x < screen.0 && !covered(wins.clone(), w.z, x, y)).map(|x| (x, y))
}

/// Whether a window is a sheet, popover or list of `base`, however deep. macOS not saying counts as yes.
fn attached_to(mut wid: u32, base: u32, parents: &HashMap<u32, u32>) -> bool {
    for _ in 0..=parents.len() {
        match parents.get(&wid) {
            None => return true,
            Some(&p) if p == base => return true,
            Some(0) => return false,
            Some(&p) => wid = p,
        }
    }
    false
}

#[derive(Default)]
struct Bar {
    /// The menus' columns and the bar's height in macOS, in points.
    x0: i32,
    x1: i32,
    h: i32,
    /// Its exact height from macOS, when it said.
    exact_h: Option<i32>,
    /// The strip and its menus on Windows are at their macOS place plus this.
    offset: (i32, i32),
    /// The app whose menus are shown.
    pid: Option<u32>,
}

impl Bar { fn height(&self) -> i32 { if self.h > 0 { self.h } else { 30 } } }

struct State {
    wins: BTreeMap<u32, Win>,
    /// macOS's screen, in points.
    screen: (i32, i32),
    /// That is the large hidden desktop for app windows (runtime::APP_DESKTOP).
    large: bool,
    /// Where the user last put a window of an app, from its macOS place: the app's next one opens there too.
    offsets: HashMap<u32, (i32, i32)>,
    bar: Bar,
    /// Apps asked for that show no window yet.
    launching: HashSet<String>,
    /// The edge the user drags, and the window RWSM itself is moving or sizing in macOS: that one's Windows
    /// window stands still until it is done.
    pull: Option<place::Pull>,
    placed: Option<u32>,
    /// Sizes to give Mac windows (the newest per window), and whether a thread is at it.
    placing: BTreeMap<u32, place::Place>,
    place_busy: bool,
    /// Windows in fullscreen, with their place before.
    fullscreen: HashMap<u32, place::Before>,
    /// Apps taken out of macOS's own full screen: when, how often.
    native_fullscreen: HashMap<u32, (u64, u32)>,
    /// Windows moved up inside macOS's screen, once each.
    fitted: HashSet<u32>,
    /// How often a window was moved off the others on the large desktop without getting free.
    parted: HashMap<u32, u8>,
    /// When the user last asked an app to close a window, and when an app lost its last one after that.
    closed_by_user: HashMap<u32, u64>,
    emptied: HashMap<u32, u64>,
    /// The last window list's places and stacking, and the app windows from back to front.
    stack: Vec<(u32, i32, Rect, Option<u32>)>,
    order: Vec<u32>,
    /// Desktop mode: the apps with a window open.
    desktop_apps: BTreeSet<String>,
}

/// Keys and buttons macOS holds down. One whose release never came (the focus went to the Start menu
/// with the Windows key down) left Control held in macOS: clicks became right clicks.
#[derive(Default)]
struct Held {
    /// The engine's name of each key, and Windows' code.
    keys: BTreeMap<&'static str, u32>,
    buttons: u8,
    /// Buttons whose press didn't go to macOS, so neither does their release.
    swallowed: u8,
    /// Parts of a wheel notch still to come, up and sideways.
    wheel: (f32, f32),
}

/// macOS's screen as last received, and the part that changed since `capture` looked (left, top, right, bottom).
#[derive(Default)]
struct Screen {
    frame: Frame,
    dirty: Option<[usize; 4]>,
    /// The same for each row: a bit for each 64th of its width.
    rows: Vec<u64>,
}

impl Screen {
    /// All of it.
    fn renew(&mut self) { self.changed([0, 0, self.frame.w, self.frame.h]); self.rows = vec![u64::MAX; self.frame.h]; }

    fn changed(&mut self, [l, t, r, b]: [usize; 4]) {
        let d = self.dirty.unwrap_or([l, t, r, b]);
        self.dirty = Some([d[0].min(l), d[1].min(t), d[2].max(r), d[3].max(b)]);
    }
}

/// The Windows drives in macOS (webdav.rs).
#[derive(Default)]
struct Share { url: String, on: bool }

type OnText = Box<dyn Fn(String) + Send + Sync>;

pub struct Streamer {
    me: Weak<Streamer>,
    root: PathBuf,
    compositor: Arc<Compositor>,
    running: AtomicBool,
    /// macOS is at its desktop and reports its windows.
    watching: Arc<AtomicBool>,
    /// Setup Assistant is open (after an update), known once the reporter has said so.
    setup_known: AtomicBool,
    setup_active: AtomicBool,
    /// It shows a screen RWSM doesn't click through: shown to the user with the app windows.
    setup_unhandled: AtomicBool,
    desktop_mode: AtomicBool,
    /// The user closed the desktop's window; an app or `show_desktop` brings it back.
    desktop_hidden: AtomicBool,
    /// Mac mode from the window's button: in fullscreen, and over with it.
    full_screen: AtomicBool,
    /// macOS's screen comes as it changes, in the engine's memory.
    live: AtomicBool,
    /// The app window that has Windows' focus (0: none), and since when.
    focused: AtomicU32,
    focused_at: AtomicU64,
    /// The last input, and the last click, key or notch.
    last_input: AtomicU64,
    last_press: AtomicU64,
    /// RWSM holds Command down in macOS, to move a window without bringing it forward: the user's keys wait.
    command_held: AtomicBool,
    /// The last click RWSM made to bring an app forward, and the app.
    raised_at: AtomicU64,
    raised_pid: AtomicU32,
    bar_clicked: AtomicU64,
    /// When the windows' places or stacking last changed, and how many lists have been read.
    stack_changed: AtomicU64,
    lists: AtomicU64,
    simulators_tuned: AtomicU64,
    /// The hung UserAccountUpdater last ended, and when macOS was last restarted to sign in.
    updater_ended: AtomicU32,
    login_restart: AtomicU64,
    // Diagnostics: frames shown, a screendump's time, and from input to the first change shown.
    frames_shown: AtomicU64,
    dump_ms: AtomicU64,
    latency_ms: AtomicU64,
    latency_wanted: AtomicBool,
    state: Mutex<State>,
    /// Locked after `state` where both are.
    held: Mutex<Held>,
    screen: Mutex<Screen>,
    /// Each window's last picture.
    frames: Mutex<HashMap<u32, Arc<Mutex<Frame>>>>,
    queue: Mutex<Vec<Event>>,
    share: Mutex<Share>,
    clipboard: Mutex<String>,
    on_clipboard: OnceLock<OnText>,
    shell: Mutex<Option<Shell>>,
    recent: Mutex<()>,
    reporter: Mutex<Option<Child>>,
    /// The reporter was ended so that a new one starts.
    new_reporter: AtomicBool,
    /// To wake them.
    capture_thread: OnceLock<Thread>,
    input_thread: OnceLock<Thread>,
    watch_thread: OnceLock<Thread>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// The button's Mac mode ("once") ended with the service that showed its window.
fn saved_desktop_mode(root: &std::path::Path) -> bool {
    let file = paths::config(root, "desktop-mode");
    let Ok(saved) = std::fs::read_to_string(&file) else { return false };
    if saved.trim() != "once" { return true; }
    _ = std::fs::remove_file(file);
    false
}

impl Streamer {
    pub fn new(root: PathBuf, compositor: Arc<Compositor>) -> Arc<Streamer> {
        Arc::new_cyclic(|me| Streamer {
            me: me.clone(),
            desktop_mode: saved_desktop_mode(&root).into(),
            root,
            compositor,
            running: Default::default(), watching: Default::default(), setup_known: Default::default(), setup_active: Default::default(),
            setup_unhandled: Default::default(), desktop_hidden: Default::default(), full_screen: Default::default(), live: Default::default(),
            focused: Default::default(), focused_at: Default::default(), last_input: Default::default(), last_press: Default::default(), command_held: Default::default(),
            raised_at: Default::default(), raised_pid: Default::default(), bar_clicked: Default::default(), stack_changed: Default::default(),
            lists: Default::default(), simulators_tuned: Default::default(), updater_ended: Default::default(), login_restart: Default::default(), frames_shown: Default::default(), dump_ms: Default::default(),
            latency_ms: Default::default(), latency_wanted: Default::default(),
            state: Mutex::new(State {
                wins: Default::default(), screen: (1920, 1080), large: false, offsets: Default::default(), bar: Default::default(), launching: Default::default(),
                pull: None, placed: None, placing: Default::default(), place_busy: false, fullscreen: Default::default(),
                native_fullscreen: Default::default(), fitted: Default::default(), parted: Default::default(), closed_by_user: Default::default(), emptied: Default::default(),
                stack: Default::default(), order: Default::default(), desktop_apps: Default::default(),
            }),
            held: Default::default(), screen: Default::default(), frames: Default::default(), queue: Default::default(), share: Default::default(),
            clipboard: Default::default(), on_clipboard: OnceLock::new(), shell: Default::default(), recent: Default::default(),
            reporter: Default::default(), new_reporter: Default::default(), capture_thread: OnceLock::new(), input_thread: OnceLock::new(),
            watch_thread: OnceLock::new(), threads: Default::default(),
        })
    }

    pub fn start(&self) {
        if self.running.swap(true, Relaxed) { return; }
        let mut threads = lock(&self.threads);
        let mut start = |run: fn(&Streamer), urgent: bool| {
            let me = self.me.upgrade().unwrap();
            threads.push(std::thread::spawn(move || {
                if urgent { unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL); } }
                run(&me)
            }));
            threads.last().unwrap().thread().clone()
        };
        let _ = self.capture_thread.set(start(Streamer::capture_loop, true));
        let _ = self.input_thread.set(start(Streamer::input_loop, true));
        let _ = self.watch_thread.set(start(Streamer::watch_loop, false));
        start(Streamer::screen_loop, true);
        start(Streamer::dump_loop, true);
        start(Streamer::bar_loop, false);
        start(Streamer::setup_assistant_loop, false);
    }

    /// Ends its threads. Commands still running in macOS are ended with the service's other children.
    pub fn stop(&self) {
        if !self.running.swap(false, Relaxed) { return; }
        self.kick();
        for thread in lock(&self.threads).drain(..) { thread.thread().unpark(); let _ = thread.join(); }
    }

    fn running(&self) -> bool { self.running.load(Relaxed) }

    /// Waits this many seconds. False when the service stops meanwhile.
    fn wait(&self, seconds: u64) -> bool {
        for _ in 0..seconds * 4 { if !self.running() { return false; } ms(250); }
        self.running()
    }

    /// Runs this on a thread of its own.
    fn background(&self, f: impl FnOnce(&Streamer) + Send + 'static) {
        let me = self.me.upgrade().unwrap();
        std::thread::spawn(move || f(&me));
    }

    fn state(&self) -> MutexGuard<'_, State> { lock(&self.state) }
    fn wake_capture(&self) { if let Some(t) = self.capture_thread.get() { t.unpark(); } }

    pub fn watching(&self) -> bool { self.watching.load(Relaxed) }
    pub fn setup_active(&self) -> bool { self.setup_active.load(Relaxed) }
    /// macOS is at its desktop with no Setup Assistant in the way.
    pub fn desktop_ready(&self) -> bool { self.watching() && self.setup_known.load(Relaxed) && !self.setup_active() }
    pub fn launching(&self) -> bool { !self.state().launching.is_empty() }
    pub fn window_count(&self) -> usize { self.state().wins.keys().filter(|&&w| w != BAR).count() }
    pub fn on_clipboard(&self, f: impl Fn(String) + Send + Sync + 'static) { let _ = self.on_clipboard.set(Box::new(f)); }

    /// Reads macOS's windows anew, now (after macOS starts or goes on).
    pub fn kick(&self) {
        if let Some(reporter) = &mut *lock(&self.reporter) { let _ = reporter.kill(); }
        if let Some(t) = self.watch_thread.get() { t.unpark(); }
    }

    // Diagnostics for the service's /api/stream.

    pub fn status_json(&self) -> Value {
        json!({
            "watching": self.watching(), "launching": self.launching(), "setup_active": self.setup_active(), "windows": self.window_count(),
            "frames": self.frames_shown.load(Relaxed), "transport": if !self.live.load(Relaxed) { "screendump" } else { "memory" },
        })
    }

    pub fn latency_json(&self) -> Value { json!({ "dump_ms": self.dump_ms.load(Relaxed), "input_to_frame_ms": self.latency_ms.load(Relaxed) }) }

    pub fn windows_json(&self) -> Value {
        self.state().wins.values().map(|w| json!({
            "wid": w.wid, "pid": w.pid, "layer": w.layer, "z": w.z, "x": w.at.x, "y": w.at.y, "w": w.at.w, "h": w.at.h, "missing": w.missing,
            "menu": w.from_bar, "trim": w.trim, "bundle": w.bundle, "identity_sent": w.identified,
        })).collect()
    }

    /// A window's last picture, as a .bmp file.
    pub fn picture(&self, wid: u32) -> Option<Vec<u8>> {
        let f = lock(&self.frames).get(&wid)?.clone();
        let f = lock(&f);
        let stride = (f.w * 3).next_multiple_of(4);
        let mut bmp = crate::qmp::bmp_header(f.w, f.h);
        for row in f.px.chunks(f.w * 4) {
            let start = bmp.len();
            bmp.extend(row.chunks(4).flat_map(|p| &p[..3]));
            bmp.resize(start + stride, 0);
        }
        Some(bmp)
    }

    // Desktop mode.

    pub fn desktop_mode(&self) -> bool { self.desktop_mode.load(Relaxed) }

    /// Shows macOS's whole screen in one window, or each Mac window as its own. Saved, and applied at once.
    pub fn set_desktop_mode(&self, on: bool) { self.change_desktop_mode(on, false); }

    /// Desktop mode with its window on the whole screen, until the user leaves fullscreen or closes it.
    pub fn open_full_screen(&self) {
        // A Mac mode that is on already stays on after the fullscreen.
        let once = !self.desktop_mode() || self.full_screen.load(Relaxed);
        self.change_desktop_mode(true, once);
        self.show_desktop();
        self.compositor.set_fullscreen(BASE | DESKTOP as u64, true);   // the window may be open already
    }

    pub(super) fn end_full_screen(&self) {
        if self.full_screen.load(Relaxed) { self.set_desktop_mode(false); }
    }

    fn change_desktop_mode(&self, on: bool, once: bool) {
        self.full_screen.store(once, Relaxed);
        let saved = paths::config(&self.root, "desktop-mode");
        let _ = if on { std::fs::write(saved, if once { "once\n" } else { "on\n" }) } else { std::fs::remove_file(saved) };
        self.desktop_hidden.store(false, Relaxed);
        if self.desktop_mode.swap(on, Relaxed) != on {
            // The next window list, about 100 ms later, brings the other mode's windows.
            let st = &mut *self.state();
            for wid in std::mem::take(&mut st.wins).into_keys() { self.compositor.close(BASE | wid as u64); }
            st.desktop_apps.clear();
            st.bar.pid = None;
            st.offsets.clear();
            st.fullscreen.clear();
            if on && self.watching() { self.sync_desktop(st, true); }
            // App windows need the flat backdrop, which only a new reporter sets. It also changes between the large desktop and
            // the usual one.
            if !on || st.large { if let Some(r) = &mut *lock(&self.reporter) { self.new_reporter.store(true, Relaxed); let _ = r.kill(); } }
        }
        if self.watching() { self.background(move |s| s.apply_desktop_profile(on)); }
    }

    /// Opens the desktop's window again after the user closed it.
    pub fn show_desktop(&self) {
        self.desktop_hidden.store(false, Relaxed);
        if self.desktop_mode() { self.sync_desktop(&mut self.state(), self.watching()); }
    }

    /// The Mac apps with a window inside the desktop's window.
    pub fn desktop_apps(&self) -> Vec<String> { self.state().desktop_apps.iter().cloned().collect() }

    fn sync_desktop(&self, st: &mut State, connected: bool) {
        // Not before macOS has its usual size again: the new reporter says so.
        let show = connected && !st.large && !self.desktop_hidden.load(Relaxed);
        st.bar.pid = None;
        st.wins.retain(|&wid, _| {
            let keep = show && wid == DESKTOP;
            if !keep { self.compositor.close(BASE | wid as u64); }
            keep
        });
        let at = Rect { x: 0, y: 0, w: st.screen.0, h: st.screen.1 };
        if !show || st.wins.get(&DESKTOP).is_some_and(|w| w.at == at) { return; }
        st.wins.insert(DESKTOP, Win { wid: DESKTOP, at, raw: at, owner: "macOS".into(), identified: true, changed: win::ticks(), ..Default::default() });
        // At first at most 1:1 and 90 % of the desktop, centred. The user sizes it from then on.
        let k = self.compositor.scale() as f64;
        let area = work_area();
        let mut frame = RECT::default();
        unsafe { AdjustWindowRectEx(&mut frame, WS_OVERLAPPEDWINDOW, 0, 0); }
        let (extra_w, extra_h) = ((frame.right - frame.left) as f64 / k, (frame.bottom - frame.top) as f64 / k);
        let (area_w, area_h) = ((area.right - area.left) as f64 / k, (area.bottom - area.top) as f64 / k);
        let fit = 1f64.min((area_w * 0.9 - extra_w) / at.w as f64).min((area_h * 0.9 - extra_h) / at.h as f64);
        let (w, h) = (at.w as f64 * fit + extra_w, at.h as f64 * fit + extra_h);
        let to = Rect { x: (area.left as f64 / k + (area_w - w) / 2.0) as i32, y: (area.top as f64 / k + (area_h - h) / 2.0) as i32, w: w as i32, h: h as i32 };
        self.compositor.show(BASE | DESKTOP as u64, 0, Kind::Desktop, "macOS (RWSM)", to, true);
        if self.full_screen.load(Relaxed) { self.compositor.set_fullscreen(BASE | DESKTOP as u64, true); }
    }

    /// Gives a Mac window's Windows window its place, or opens it.
    fn sync(&self, st: &mut State, wid: u32) {
        if let Some(at) = st.wins.get(&wid).map(|w| w.at) { self.sync_at(st, wid, at); }
    }

    /// The same, for a window that is shown as it was here in macOS.
    fn sync_at(&self, st: &mut State, wid: u32, at: Rect) {
        let offset = if wid == BAR || st.wins.get(&wid).is_none_or(|w| w.from_bar) { (0, 0) } else { self.offset(st, wid) };
        let hidden = st.wins.get(&wid).is_some_and(|w| !w.is_app() && !w.from_bar) && st.wins[&self.base(st, wid)].minimized;
        let Some(w) = st.wins.get_mut(&wid) else { return };
        let id = BASE | wid as u64;
        // Not before its shape is known.
        let visible = !hidden && (w.layer != POPUP && !w.from_bar || w.trim.is_some() || w.at.w <= 40 || w.at.h <= 40);
        if wid == BAR || w.from_bar {
            let margin = if w.from_bar { BAR_MARGIN } else { 0 };
            let to = Rect { x: w.at.x + st.bar.offset.0 + margin, y: w.at.y + st.bar.offset.1, ..w.at };
            self.compositor.show(id, w.pid, Kind::Menu, if wid == BAR { "Menu bar" } else { &w.owner }, to, visible);
            return;
        }
        let to = Rect { x: at.x + offset.0, y: at.y + offset.1, ..at };
        self.compositor.show(id, w.pid, if w.is_app() { Kind::App } else { Kind::Menu }, &w.owner, to, visible);
        if !std::mem::replace(&mut w.identified, true) && apps::safe_bundle_id(&w.bundle) {
            let (bundle, name) = (w.bundle.clone(), if w.owner.is_empty() { w.bundle.clone() } else { w.owner.clone() });
            // The compositor opens the window on its own thread, late when it is busy.
            self.background(move |s| { (0..100).any(|_| { ms(50); s.compositor.identify(id, &bundle, &name) }); });
        }
    }

    /// The window that a sheet, popover or menu goes with. An app's window: itself.
    fn base(&self, st: &State, wid: u32) -> u32 {
        let mut base = &st.wins[&wid];
        for _ in 0..st.wins.len() {
            if base.offset.is_some() { break; }
            let Some(parent) = base.parent.and_then(|p| st.wins.get(&p)) else { break };
            base = parent;
        }
        if base.offset.is_none() && !base.is_app() {
            // A menu: of the window that has the focus, else of its app's front one.
            let app = |w: &&Win| w.is_app() && w.pid == base.pid;
            base = st.wins.get(&self.focused.load(Relaxed)).filter(app).or_else(|| st.real().filter(app).max_by_key(|w| w.z)).unwrap_or(base);
        }
        base.wid
    }

    /// What to add to a window's macOS place for its place on Windows. Each window has its own: the user
    /// moves them one by one. Sheets, popovers and menus go by their window's.
    fn offset(&self, st: &mut State, wid: u32) -> (i32, i32) {
        let base = &st.wins[&self.base(st, wid)];
        let (wid, pid, at) = (base.wid, base.pid, base.at);
        if let Some(offset) = base.offset { return offset; }
        let offset = if st.large && base.is_app() { self.opens_at(st, pid, at) } else { *st.offsets.entry(pid).or_insert_with(|| {
            // An app's first window: where it is in macOS, but inside the main monitor.
            let k = self.compositor.scale();
            let area = work_area();
            let [left, top, right, bottom] = [area.left, area.top, area.right, area.bottom].map(|v| (v as f32 / k).round() as i32);
            let inside = |from: i32, size: i32, low: i32, high: i32| low.max(from.min(high - size)) - from;
            (inside(at.x, at.w, left, right), inside(at.y, at.h, top, bottom))
        }) };
        if let Some(w) = st.wins.get_mut(&wid).filter(|w| w.is_app()) { w.offset = Some(offset); }
        offset
    }

    /// The same for a new window on the large desktop, where its macOS place says nothing: beside its app's front one, else in the
    /// middle of the main monitor, and never exactly over another one.
    fn opens_at(&self, st: &State, pid: u32, at: Rect) -> (i32, i32) {
        const STEP: i32 = 28;
        let k = self.compositor.scale();
        let area = work_area();
        let [left, top, right, bottom] = [area.left, area.top, area.right, area.bottom].map(|v| (v as f32 / k).round() as i32);
        let hosts: Vec<(&Win, (i32, i32))> = st.real().filter_map(|w| { let (x, y) = w.offset?; Some((w, (w.at.x + x, w.at.y + y))) }).collect();
        let (mut x, mut y) = hosts.iter().filter(|(w, _)| w.pid == pid).max_by_key(|(w, _)| w.z).map_or(((left + right - at.w) / 2, (top + bottom - at.h) / 2), |&(_, (x, y))| (x + STEP, y + STEP));
        for _ in 0..hosts.len() {
            if !hosts.iter().any(|&(_, (hx, hy))| (hx - x).abs() < 10 && (hy - y).abs() < 10) { break; }
            (x, y) = (x + STEP, y + STEP);
        }
        (left.max(x.min(right - at.w)) - at.x, top.max(y.min(bottom - at.h)) - at.y)
    }

    fn window(&self, id: u64) -> Option<Win> { self.state().wins.get(&wid(id)?).cloned() }
}

/// The main monitor without the taskbar, in pixels.
fn work_area() -> RECT {
    let mut area = RECT::default();
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0); }
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(wid: u32, x: i32, y: i32, w: i32, h: i32, z: i32) -> Win { Win { wid, z, at: Rect { x, y, w, h }, ..Default::default() } }

    #[test]
    fn finds_free_title_points() {
        let target = window(1, 100, 100, 500, 400, 0);
        let free = |others: &[Win]| title_point(&target, others.iter(), (1920, 1080));
        assert_eq!(free(&[]), Some((350, 105)));
        assert_eq!(free(&[window(2, 0, 0, 1920, 1080, 1)]), None);
        let half = [window(2, 300, 100, 200, 400, 1)];
        let (x, y) = free(&half).unwrap();
        assert!(!covered(half.iter(), 0, x, y) && covered(half.iter(), 0, 350, 105) && !covered(half.iter(), 1, 350, 105));
    }

    #[test]
    fn knows_attached_windows() {
        // Safari (1) with its address suggestions (2), a list of those (3), Privacy Report (4).
        let parents = HashMap::from([(1, 0), (2, 1), (3, 2), (4, 0)]);
        assert!(attached_to(2, 1, &parents) && attached_to(3, 1, &parents));
        assert!(!attached_to(1, 4, &parents) && !attached_to(2, 4, &parents));
        assert!(attached_to(9, 1, &parents));   // macOS didn't say
        assert!(!attached_to(5, 1, &HashMap::from([(5, 6), (6, 5)])));   // never loops
    }
}
