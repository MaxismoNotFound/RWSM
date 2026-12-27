//! The app library: the shelf of Mac apps, the apps that come with macOS, installing, and the runtime's state.
use crate::api::{self, Json};
use crate::draw::{self, center, rect, rgb, width, Canvas, Picture};
use crate::i18n::tr;
use crate::ui::{self, dp, font, h, pal, toast, Deco, Font, Kind, Tone};
use crate::{go, settings, view, Id, View};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

struct Builtin { id: &'static str, name: &'static str, path: &'static str }
const fn builtin(id: &'static str, name: &'static str, path: &'static str) -> Builtin { Builtin { id, name, path } }

/// Shown in the System Apps folder.
const SYSTEM_APPS: [Builtin; 38] = [
    builtin("com.apple.finder", "Finder", "/System/Library/CoreServices/Finder.app"),
    builtin("com.apple.systempreferences", "System Settings", "/System/Applications/System Settings.app"),
    builtin("com.apple.Console", "Console", "/System/Applications/Utilities/Console.app"),
    builtin("com.apple.DiskUtility", "Disk Utility", "/System/Applications/Utilities/Disk Utility.app"),
    builtin("com.apple.MobileSMS", "Messages", "/System/Applications/Messages.app"),
    builtin("com.apple.FaceTime", "FaceTime", "/System/Applications/FaceTime.app"),
    builtin("com.apple.Terminal", "Terminal", "/System/Applications/Utilities/Terminal.app"),
    builtin("com.apple.ActivityMonitor", "Activity Monitor", "/System/Applications/Utilities/Activity Monitor.app"),
    builtin("com.apple.calculator", "Calculator", "/System/Applications/Calculator.app"),
    builtin("com.apple.iCal", "Calendar", "/System/Applications/Calendar.app"),
    builtin("com.apple.Notes", "Notes", "/System/Applications/Notes.app"),
    builtin("com.apple.reminders", "Reminders", "/System/Applications/Reminders.app"),
    builtin("com.apple.Preview", "Preview", "/System/Applications/Preview.app"),
    builtin("com.apple.Photos", "Photos", "/System/Applications/Photos.app"),
    builtin("com.apple.Music", "Music", "/System/Applications/Music.app"),
    builtin("com.apple.mail", "Mail", "/System/Applications/Mail.app"),
    builtin("com.apple.Maps", "Maps", "/System/Applications/Maps.app"),
    builtin("com.apple.weather", "Weather", "/System/Applications/Weather.app"),
    builtin("com.apple.clock", "Clock", "/System/Applications/Clock.app"),
    builtin("com.apple.AddressBook", "Contacts", "/System/Applications/Contacts.app"),
    builtin("com.apple.QuickTimePlayerX", "QuickTime Player", "/System/Applications/QuickTime Player.app"),
    builtin("com.apple.shortcuts", "Shortcuts", "/System/Applications/Shortcuts.app"),
    builtin("com.apple.freeform", "Freeform", "/System/Applications/Freeform.app"),
    builtin("com.apple.Stickies", "Stickies", "/System/Applications/Stickies.app"),
    builtin("com.apple.FontBook", "Font Book", "/System/Applications/Font Book.app"),
    builtin("com.apple.ScriptEditor2", "Script Editor", "/System/Applications/Utilities/Script Editor.app"),
    builtin("com.apple.SystemProfiler", "System Information", "/System/Applications/Utilities/System Information.app"),
    builtin("com.apple.screenshot.launcher", "Screenshot", "/System/Applications/Utilities/Screenshot.app"),
    builtin("com.apple.Automator", "Automator", "/System/Applications/Automator.app"),
    builtin("com.apple.podcasts", "Podcasts", "/System/Applications/Podcasts.app"),
    builtin("com.apple.TV", "TV", "/System/Applications/TV.app"),
    builtin("com.apple.iBooksX", "Books", "/System/Applications/Books.app"),
    builtin("com.apple.Passwords", "Passwords", "/System/Applications/Passwords.app"),
    builtin("com.apple.PhotoBooth", "Photo Booth", "/System/Applications/Photo Booth.app"),
    builtin("com.apple.VoiceMemos", "Voice Memos", "/System/Applications/VoiceMemos.app"),
    builtin("com.apple.stocks", "Stocks", "/System/Applications/Stocks.app"),
    builtin("com.apple.Chess", "Chess", "/System/Applications/Chess.app"),
    builtin("com.apple.Dictionary", "Dictionary", "/System/Applications/Dictionary.app"),
];
/// Offered on the shelf until they're in the library. Apps downloaded from the App Store join by themselves.
const SUGGESTED: [Builtin; 2] = [
    builtin("com.apple.Safari", "Safari", "/Applications/Safari.app"),
    builtin("com.apple.AppStore", "App Store", "/System/Applications/App Store.app"),
];

const NOT_RESPONDING: &str = "WSM's background service isn't responding. Close and reopen WSM.";
const AWAKE: [&str; 5] = ["ready", "waiting_for_guest", "setup_attention", "booting", "starting"];

// Timer keys (1 is the short message's, 100 on are settings', 200 on setup's, 1000 on the apps being opened).
const RUNTIME: usize = 10;
const APPS: usize = 11;
const INSTALL: usize = 12;
const ICONS: usize = 13;
const OPENING: usize = 1000;

#[derive(Clone, PartialEq, Debug)]
struct App { id: String, name: String, version: String, arm64: bool }

#[derive(Clone, PartialEq, Debug)]
struct Install { percent: u32, stage: String, file: String }

#[derive(Clone, PartialEq, Debug)]
enum What { App, Builtin(&'static str), Suggest(usize), Folder, Installing(u32), Add }

#[derive(Clone, PartialEq, Debug)]
struct Tile { what: What, id: String, name: String, tip: String, note: String, busy: bool, running: bool }

#[derive(Default)]
struct State {
    apps: Vec<App>,
    runtime: String,
    setup: Option<(bool, String, f64)>,   // running, state, percent
    busy: HashSet<String>,
    running: HashSet<String>,
    install: Option<Install>,
    last_job: i64,
    runtime_seq: u64,
    shelf: Vec<Tile>,
    grid: Vec<Tile>,
}

#[derive(Default)]
struct Icon { picture: Option<Picture>, png: Vec<u8>, registered: bool, tries: usize, next: Option<Instant>, asked: bool }

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
    static ICON: RefCell<HashMap<String, Icon>> = RefCell::new(HashMap::new());
    static HEAD: Cell<HWND> = const { Cell::new(null_mut()) };
    static FOLDER: Cell<HWND> = const { Cell::new(null_mut()) };
    static TONE: Cell<Tone> = const { Cell::new(Tone::Faint) };
    static OPENED: Cell<usize> = const { Cell::new(0) };
    static SLOW_DISK_SAID: Cell<bool> = const { Cell::new(false) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R { S.with_borrow_mut(f) }
pub fn runtime_state() -> String { with(|s| s.runtime.clone()) }
pub fn awake() -> bool { with(|s| AWAKE.contains(&s.runtime.as_str())) }

// ---------- the window's parts ----------
pub fn create() {
    let p = ui::create_pane("Mac apps");
    HEAD.set(p);
    ui::create(p, Id::LibTitle, Kind::Text(Font::Title, Tone::Ink), "Mac apps", false);
    ui::create(p, Id::LibCount, Kind::Text(Font::Strong, Tone::Faint), "", false);
    ui::create(p, Id::Status, Kind::Text(Font::Body, Tone::Soft), "Checking the runtime…", false);
    ui::create(p, Id::StatusAction, Kind::Link, "", false);
    ui::show(Id::StatusAction, false);
    // Never shown: a text before a list or a field is its name for screen readers.
    ui::create(p, Id::None, Kind::Text(Font::Body, Tone::Ink), "Language", false);
    ui::create(p, Id::Language, Kind::Combo, "", false);
    crate::fill_languages(Id::Language);
    ui::create(p, Id::Install, Kind::Primary, "Install app", false);
    ui::create(p, Id::OpenSettings, Kind::Glyph('\u{E713}'), "Settings", false);
    ui::set_tip(Id::OpenSettings, "Settings");
    ui::create(p, Id::None, Kind::Text(Font::Body, Tone::Ink), "Installed apps", false);
    ui::create(p, Id::Shelf, Kind::List, "Installed apps", false);

    let p = ui::create_pane("System Apps");
    FOLDER.set(p);
    ui::create(p, Id::SysTitle, Kind::Text(Font::Title, Tone::Ink), "System Apps", false);
    ui::create(p, Id::SysClose, Kind::Glyph('\u{E711}'), "Close System Apps", false);
    ui::create(p, Id::None, Kind::Text(Font::Body, Tone::Ink), "System Apps", false);
    ui::create(p, Id::SysGrid, Kind::List, "System Apps", false);
    for id in [Id::Shelf, Id::SysGrid] {
        unsafe { SendMessageW(h(id), LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_DOUBLEBUFFER | LVS_EX_ONECLICKACTIVATE | LVS_EX_INFOTIP) as isize) };
    }
    resized();
    render();
}

/// The tiles' size follows the screen's scaling. The list only needs to know the size of a tile's
/// picture: the picture is the whole tile, drawn in draw_tile.
pub fn resized() {
    ICON.with_borrow_mut(|m| for i in m.values_mut() { i.picture = Picture::decode(&i.png, dp(76)); });
    for id in [Id::Shelf, Id::SysGrid] {
        unsafe {
            let images = ImageList_Create(dp(148), dp(150), ILC_COLOR32, 1, 1);
            let old = SendMessageW(h(id), LVM_SETIMAGELIST, LVSIL_NORMAL as usize, images as isize);
            if old != 0 { ImageList_Destroy(old as HIMAGELIST); }
            SendMessageW(h(id), LVM_SETICONSPACING, 0, (dp(164) | dp(168) << 16) as isize);
            SendMessageW(h(id), LVM_ARRANGE, LVA_DEFAULT as usize, 0);
        }
    }
}

pub fn layout(c: &RECT, head: bool, folder: bool) {
    ui::place_pane(HEAD.get(), head.then_some(*c));
    ui::place_pane(FOLDER.get(), folder.then_some(*c));
    let pad = dp(32);
    if head {
        let mut l = ui::Layout::new(HEAD.get());
        l.deco(Deco::Logo(rect(pad, dp(26), dp(52), dp(52))));
        let x = pad + dp(68);
        let title = ui::natural_size(h(Id::LibTitle));
        l.put(h(Id::LibTitle), x, dp(20), title.0, title.1);
        if ui::shown(Id::LibCount) {
            let n = ui::natural_size(h(Id::LibCount));
            l.put(h(Id::LibCount), x + title.0 + dp(12), dp(20) + title.1 - n.1 - dp(6), n.0, n.1);
        }
        let y = dp(20) + title.1 + dp(2);
        let mut right = l.w - pad;
        for id in [Id::OpenSettings, Id::Install, Id::Language] {
            let (w, hh) = ui::natural_size(h(id));
            right -= w;
            l.put(h(id), right, dp(34), w, hh);
            right -= dp(10);
        }
        let (sw, sh) = ui::natural_size(h(Id::Status));
        let sw = sw.min(right - x - dp(18));
        l.deco(Deco::Dot(rect(x, y + (sh - dp(9)) / 2, dp(9), dp(9)), TONE.get()));
        l.put(h(Id::Status), x + dp(18), y, sw, sh);
        if ui::shown(Id::StatusAction) {
            let a = ui::natural_size(h(Id::StatusAction));
            l.put(h(Id::StatusAction), x + dp(26) + sw, y - dp(2), a.0, a.1);
        }
        l.put(h(Id::Shelf), pad - dp(8), dp(112), l.w - pad, l.h - dp(112));
        l.finish();
    }
    if folder {
        let mut l = ui::Layout::new(FOLDER.get());
        let title = ui::natural_size(h(Id::SysTitle));
        l.put(h(Id::SysTitle), pad, dp(28), title.0, title.1);
        l.put(h(Id::SysClose), l.w - pad - dp(36), dp(30), dp(36), dp(36));
        l.put(h(Id::SysGrid), pad - dp(8), dp(92), l.w - pad, l.h - dp(92));
        l.finish();
    }
}

pub fn on_click(id: Id) {
    match id {
        Id::Install => add_app(),
        Id::OpenSettings => go(View::Settings),
        Id::SysClose => go(View::Library),
        Id::StatusAction => if runtime_state() == "crashed" { settings::start_runtime() } else { go(View::Setup) },
        _ => {}
    }
}

// ---------- tiles ----------
fn note(s: &State, id: &str, name: &str, arm64: bool) -> (String, bool, bool) {
    let (busy, running) = (s.busy.contains(id), s.running.contains(name));
    let text = if busy { "Opening…" } else if running { "Open" } else if arm64 { "Apple silicon only" } else { "" };
    (tr(text), busy, running && !busy)
}

fn app_tile(s: &State, a: &App) -> Tile {
    let (note, busy, running) = note(s, &a.id, &a.name, a.arm64);
    Tile { what: What::App, id: a.id.clone(), name: a.name.clone(), tip: format!("{} {}", a.name, a.version).trim().into(), note, busy, running }
}

fn shelf_tiles(s: &State) -> Vec<Tile> {
    let plain = |what, name: String, tip: String, note: String| Tile { what, id: String::new(), name, tip, note, busy: false, running: false };
    let mut tiles: Vec<Tile> = s.apps.iter().filter(|a| SYSTEM_APPS.iter().all(|b| b.id != a.id)).map(|a| app_tile(s, a)).collect();
    tiles.push(plain(What::Folder, tr("System Apps"), String::new(), tr(&format!("{} apps", SYSTEM_APPS.len()))));
    if let Some(i) = &s.install {
        let stage = if i.stage.is_empty() { "Installing…" } else { &i.stage };
        tiles.push(plain(What::Installing(i.percent), app_name_of(&i.file), String::new(), tr(stage)));
    }
    for (n, b) in SUGGESTED.iter().enumerate() {
        let adding = s.install.as_ref().is_some_and(|i| i.file == file_name(b.path));
        if !adding && s.apps.iter().all(|a| a.id != b.id) {
            tiles.push(plain(What::Suggest(n), b.name.into(), tr(&format!("Add {} to your apps", b.name)), tr("Built into macOS · Add")));
        }
    }
    tiles.push(plain(What::Add, tr("Add app"), String::new(), tr("or drop a file")));
    tiles
}

fn grid_tiles(s: &State) -> Vec<Tile> {
    SYSTEM_APPS.iter().map(|b| match s.apps.iter().find(|a| a.id == b.id) {
        Some(a) => app_tile(s, a),
        None => {
            let (note, busy, running) = note(s, b.id, b.name, false);
            Tile { what: What::Builtin(b.path), id: b.id.into(), name: tr(b.name), tip: tr(b.name), note, busy, running }
        }
    }).collect()
}

fn file_name(path: &str) -> &str { path.rsplit(['\\', '/']).next().unwrap_or(path) }

/// "Editor.dmg" -> "Editor"
fn app_name_of(file: &str) -> String {
    if file.is_empty() { return "App".into(); }
    match file.rsplit_once('.') {
        Some((name, ext)) if ["dmg", "pkg", "mpkg", "zip", "tgz", "tar", "gz", "app"].contains(&ext.to_ascii_lowercase().as_str()) => name.into(),
        _ => file.into(),
    }
}

pub fn render() {
    let (shelf, grid, count) = with(|s| (shelf_tiles(s), grid_tiles(s), s.apps.len()));
    ui::set_text(Id::LibCount, &count.to_string());
    ui::show(Id::LibCount, count > 0);
    want_icons();
    let old = with(|s| std::mem::replace(&mut s.shelf, shelf.clone()));
    sync(h(Id::Shelf), &old, &shelf);
    let old = with(|s| std::mem::replace(&mut s.grid, grid.clone()));
    sync(h(Id::SysGrid), &old, &grid);
}

/// Changes only what differs, so the list keeps its place, its focus and a screen reader's.
fn sync(list: HWND, old: &[Tile], new: &[Tile]) {
    let same = |a: &Tile, b: &Tile| a.id == b.id && std::mem::discriminant(&a.what) == std::mem::discriminant(&b.what);
    let focus = |i: usize| unsafe {
        let item = LVITEMW { stateMask: LVIS_FOCUSED, state: LVIS_FOCUSED, ..std::mem::zeroed() };
        SendMessageW(list, LVM_SETITEMSTATE, i, &item as *const _ as isize);
    };
    unsafe {
        let focused = old.get(SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) as usize);
        let kept: Vec<&Tile> = old.iter().filter(|t| new.iter().any(|x| same(x, t))).collect();
        // The list shows a new item last, wherever it's inserted: one that belongs further up needs a fresh list.
        let fresh = kept.len() > new.len() || !kept.iter().zip(new).all(|(a, b)| same(a, b));
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        if fresh { SendMessageW(list, LVM_DELETEALLITEMS, 0, 0); }
        else { for i in (0..old.len()).rev() { if !new.iter().any(|t| same(t, &old[i])) { SendMessageW(list, LVM_DELETEITEM, i, 0); } } }
        for (i, t) in new.iter().enumerate() {
            let before = kept.get(i).filter(|_| !fresh);
            if before.is_some_and(|b| *b == t) { continue; }
            // What a screen reader says; draw_tile shows the two parts on their own lines.
            let label = ui::wide(&if t.note.is_empty() { t.name.clone() } else { format!("{}, {}", t.name, t.note) });
            let item = LVITEMW { mask: LVIF_TEXT, iItem: i as i32, pszText: label.as_ptr() as _, ..std::mem::zeroed() };
            if before.is_some() {
                SendMessageW(list, LVM_SETITEMTEXTW, i, &item as *const _ as isize);
                SendMessageW(list, LVM_REDRAWITEMS, i, i as isize);
            } else {
                SendMessageW(list, LVM_INSERTITEMW, 0, &item as *const _ as isize);
            }
        }
        // Tab comes to an app, not to an empty list.
        if fresh || focused.is_none() {
            let at = focused.and_then(|f| new.iter().position(|t| same(t, f))).unwrap_or(0);
            focus(at);
            if fresh { SendMessageW(list, LVM_ENSUREVISIBLE, at, 0); }
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        if fresh || old != new { InvalidateRect(list, null(), 1); }
    }
}

fn tile(list: Id, index: i32) -> Option<Tile> {
    with(|s| if list == Id::Shelf { &s.shelf } else { &s.grid }.get(index as usize).cloned())
}

pub unsafe fn on_list(list: Id, lp: LPARAM) -> LRESULT {
    match (*(lp as *const NMHDR)).code {
        NM_CUSTOMDRAW => {
            let n = &*(lp as *const NMLVCUSTOMDRAW);
            match n.nmcd.dwDrawStage {
                CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW as LRESULT,
                CDDS_ITEMPREPAINT => {
                    // An empty box: the list is only measuring.
                    if let Some(t) = tile(list, n.nmcd.dwItemSpec as i32).filter(|_| width(&n.nmcd.rc) > 0) { draw_tile(&n.nmcd, &t); }
                    CDRF_SKIPDEFAULT as LRESULT
                }
                _ => CDRF_DODEFAULT as LRESULT,
            }
        }
        LVN_ITEMACTIVATE => {
            if let Some(t) = tile(list, (*(lp as *const NMITEMACTIVATE)).iItem) { activate(&t); }
            0
        }
        LVN_GETINFOTIPW => {
            let n = &*(lp as *const NMLVGETINFOTIPW);
            let text = tile(list, n.iItem).map(|t| t.tip).unwrap_or_default();
            let text = ui::wide(&text.chars().take((n.cchTextMax as usize).saturating_sub(1) / 2).collect::<String>());
            std::ptr::copy_nonoverlapping(text.as_ptr(), n.pszText, text.len());
            0
        }
        _ => 0,
    }
}

fn activate(t: &Tile) {
    match t.what {
        What::App => open_app(t.id.clone(), t.name.clone()),
        What::Builtin(path) => add_builtin(&t.name, path),
        What::Suggest(n) => add_builtin(SUGGESTED[n].name, SUGGESTED[n].path),
        What::Folder => go(View::SystemApps),
        What::Add => add_app(),
        What::Installing(_) => {}
    }
}

fn draw_tile(n: &NMCUSTOMDRAW, t: &Tile) {
    let list = n.hdr.hwndFrom;
    let mut r = rect(LVIR_ICON as i32, 0, 0, 0);
    let state = unsafe {
        SendMessageW(list, LVM_GETITEMRECT, n.dwItemSpec, &mut r as *mut _ as isize);
        SendMessageW(list, LVM_GETITEMSTATE, n.dwItemSpec, (LVIS_FOCUSED | LVIS_SELECTED) as isize) as u32
    };
    // The list pads the picture a little: keep to the size asked for.
    r = center(&r, dp(148).min(width(&r)), dp(150).min(draw::height(&r)));
    let p = pal();
    let dc = n.hdc;
    let g = Canvas::new(dc);
    let hot = n.uItemState & CDIS_HOT != 0;
    if hot { g.round(&r, dp(12), p.card); }
    let keyboard = unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == list && SendMessageW(list, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    };
    if keyboard && state & LVIS_FOCUSED != 0 { g.outline(&r, dp(12), p.accent, 2.0, false); }

    let icon = rect(r.left + (width(&r) - dp(76)) / 2, r.top + dp(12), dp(76), dp(76));
    match &t.what {
        What::App | What::Builtin(_) => picture(&g, dc, &t.id, &t.name, &icon),
        What::Suggest(n) => suggestion(&g, *n, &icon),
        What::Folder => {
            g.round(&icon, dp(18), if hot { p.hover } else { p.card });
            g.outline(&icon, dp(18), p.line, 1.0, false);
            for (i, b) in SYSTEM_APPS.iter().take(4).enumerate() {
                let (cx, cy) = ((i % 2) as i32, (i / 2) as i32);
                picture(&g, dc, b.id, b.name, &rect(icon.left + dp(10) + cx * dp(30), icon.top + dp(10) + cy * dp(30), dp(26), dp(26)));
            }
        }
        What::Installing(percent) => {
            let ring = center(&icon, dp(64), dp(64));
            g.arc(&ring, 0.0, 360.0, p.line, dp(6) as f32);
            g.arc(&ring, 0.0, (*percent).min(100) as f32 * 3.6, p.accent, dp(6) as f32);
        }
        What::Add => {
            g.outline(&icon, dp(18), if hot { p.accent } else { p.faint }, 1.5, true);
            draw::text(dc, "\u{E710}", &icon, font(Font::BigGlyph), if hot { p.accent } else { p.faint }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }
    if t.running { g.dot(&rect(r.left + width(&r) / 2 - dp(3), icon.bottom + dp(5), dp(6), dp(6)), p.ok); }
    let line = |y: i32| rect(r.left + dp(4), y, width(&r) - dp(8), dp(20));
    const ONE: DRAW_TEXT_FORMAT = DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
    draw::text(dc, &t.name, &line(icon.bottom + dp(14)), font(Font::Strong), if t.what == What::Add { p.soft } else { p.ink }, ONE);
    draw::text(dc, &t.note, &line(icon.bottom + dp(35)), font(Font::Small), if t.busy { p.accent } else { p.faint }, ONE);
}

/// The app's icon, or its first letter until there is one.
fn picture(g: &Canvas, dc: HDC, id: &str, name: &str, r: &RECT) {
    ICON.with_borrow(|m| match m.get(id).and_then(|i| i.picture.as_ref()) {
        Some(pic) => g.picture(pic, r),
        None => {
            let p = pal();
            g.gradient(r, width(r) / 4, p.brand1, p.brand2);
            let letter: String = name.trim().chars().next().unwrap_or('?').to_uppercase().collect();
            draw::text(dc, &letter, r, font(if width(r) < dp(40) { Font::Strong } else { Font::Title }), p.on_brand, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    });
}

/// Safari and the App Store, before macOS has given WSM their icons.
fn suggestion(g: &Canvas, n: usize, r: &RECT) {
    const WHITE: COLORREF = rgb(255, 255, 255);
    let r = center(r, dp(66), dp(66));
    let radius = width(&r) / 4;
    if n == 0 {
        g.round(&r, radius, WHITE);
        let c = center(&r, dp(51), dp(51));
        g.gradient(&c, dp(26), rgb(30, 200, 255), rgb(26, 109, 255));
        g.triangle64(&r, [(47.0, 17.0), (35.5, 35.5), (28.5, 28.5)], rgb(255, 59, 48));
        g.triangle64(&r, [(17.0, 47.0), (28.5, 28.5), (35.5, 35.5)], WHITE);
    } else {
        g.gradient(&r, radius, rgb(29, 192, 251), rgb(26, 116, 240));
        for (a, b) in [((26.0, 14.0), (44.0, 47.0)), ((38.0, 14.0), (20.0, 47.0)), ((13.0, 40.0), (51.0, 40.0))] { g.line64(&r, a, b, WHITE, 5.0); }
    }
}

// ---------- icons ----------
/// Notes which icons the tiles need. An app that just joined the library gets its real icon then.
fn want_icons() {
    let apps: Vec<(String, bool)> = with(|s| s.apps.iter().map(|a| (a.id.clone(), true))
        .chain(SYSTEM_APPS.iter().filter(|b| s.apps.iter().all(|a| a.id != b.id)).map(|b| (b.id.to_string(), false))).collect());
    ICON.with_borrow_mut(|m| for (id, registered) in apps {
        let i = m.entry(id).or_insert_with(|| Icon { next: Some(Instant::now()), registered, ..Default::default() });
        if registered && !i.registered { i.registered = true; i.next = Some(Instant::now()); }
    });
}

/// Loads the icons that are due. One that isn't there yet (WSM still starting, the icon still being
/// made) is tried again soon, then less often.
fn load_icons() {
    ui::after(ICONS, 1000, load_icons);
    if view() == View::Setup { return; }
    let now = Instant::now();
    let due: Vec<String> = ICON.with_borrow_mut(|m| m.iter_mut().filter(|(_, i)| !i.asked && i.next.is_some_and(|t| t <= now))
        .map(|(id, i)| { i.asked = true; id.clone() }).collect());
    if due.is_empty() { return; }
    ui::task(move || due.into_iter().map(|id| {
        let png = api::http("GET", &format!("/api/apps/icon?id={}", url_encode(&id)), "").ok().filter(|r| r.0 == 200).map(|r| r.1);
        (id, png)
    }).collect::<Vec<_>>(), |loaded| {
        const RETRY_MS: [u64; 4] = [1500, 4000, 10000, 30000];
        ICON.with_borrow_mut(|m| for (id, png) in loaded {
            let Some(i) = m.get_mut(&id) else { continue };
            i.asked = false;
            match png.and_then(|png| Picture::decode(&png, dp(76)).map(|p| (p, png))) {
                Some((picture, png)) => { i.picture = Some(picture); i.png = png; i.next = None; i.tries = 0; }
                None => { i.next = Some(Instant::now() + Duration::from_millis(RETRY_MS[i.tries.min(3)])); i.tries += 1; }
            }
        });
        for id in [Id::Shelf, Id::SysGrid] { unsafe { InvalidateRect(h(id), null(), 0) }; }
    });
}

fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

// ---------- opening ----------
fn open_app(id: String, name: String) {
    if !with(|s| s.busy.insert(id.clone())) { return; }
    render();
    let ask = id.clone();
    ui::task(move || api::post("/api/apps/launch", &ask), move |r| {
        match &r {
            None => toast(NOT_RESPONDING, Tone::Bad),
            Some(v) if v["ok"] == Value::Bool(false) => toast(&v.error_or(&format!("{name} couldn't open.")), Tone::Bad),
            Some(v) if !v.s("hint").is_empty() => toast(v.s("hint"), Tone::Ink),
            _ => {}
        }
        let key = OPENING + OPENED.replace(OPENED.get() + 1);
        watch_opening(key, id, name, Instant::now(), false);
    });
}

/// "Opening…" stays until the app's window shows up (or give up after a while).
fn watch_opening(key: usize, id: String, name: String, since: Instant, mut checked: bool) {
    ui::after(key, 400, move || {
        let stop = |id: &str| { with(|s| s.busy.remove(id)); render(); };
        if with(|s| s.running.contains(&name)) || since.elapsed() > Duration::from_secs(45) { stop(&id); return; }
        // No window after a while: ask macOS why instead of waiting in silence (#155).
        if !checked && since.elapsed() > Duration::from_secs(20) {
            checked = true;
            let (ask, id, name) = (id.clone(), id.clone(), name.clone());
            ui::task(move || api::post("/api/apps/check", &ask), move |c| {
                if with(|s| s.running.contains(&name)) || !c.ok() { return; }
                if !["", "running"].contains(&c.s("reason")) {
                    ui::cancel(key);
                    stop(&id);
                    toast(Some(c.s("message")).filter(|m| !m.is_empty()).unwrap_or(&format!("{name} didn't open.")), Tone::Bad);
                } else if !c.s("message").is_empty() {
                    toast(c.s("message"), Tone::Ink);
                }
            });
        }
        watch_opening(key, id, name, since, checked);
    });
}

// ---------- installing ----------
fn add_app() {
    ui::task(|| api::post("/api/dialog/pick-app", ""), |pick| if pick.ok() { install_file(pick.s("path").to_string()); });
}

fn add_builtin(name: &str, path: &'static str) {
    if with(|s| s.install.is_some()) { toast("Another app is being added. One moment.", Tone::Ink); return; }
    let failed = format!("Couldn't add {name}.");
    ui::task(move || api::post("/api/apps/add-builtin", path), move |r| install_started(r, 5, file_name(path), &failed));
}

pub fn install_file(path: String) {
    let name = file_name(&path).to_string();
    let failed = format!("Couldn't install {name}.");
    ui::task(move || api::post("/api/apps/install", &path), move |r| install_started(r, 2, &name, &failed));
}

fn install_started(r: Option<Value>, percent: u32, file: &str, failed: &str) {
    if r.is_none() { toast(NOT_RESPONDING, Tone::Bad); return; }
    if !r.ok() { toast(&r.error_or(failed), Tone::Bad); return; }
    with(|s| s.install = Some(Install { percent, stage: "Getting ready".into(), file: file.into() }));
    render();
    poll_install();
}

/// Installs can also start from File Explorer, so the library always watches for them.
fn poll_install() {
    ui::cancel(INSTALL);
    ui::task(|| api::get("/api/apps/install/status"), |r| {
        let job = r.n("job") as i64;
        if let Some(s) = r.filter(|_| job != 0) {
            let (was_running, last) = with(|st| (st.install.is_some(), st.last_job));
            if s.b("running") {
                with(|st| st.install = Some(Install { percent: s.n("percent") as u32, stage: s.s("stage").into(), file: s.s("file").into() }));
                render();
            } else if s.b("done") && job != last && (was_running || last != 0) {
                install_finished(&s);
            }
            if s.b("done") { with(|st| st.last_job = job); }
        } else {
            with(|st| if st.last_job == 0 { st.last_job = -1; });
        }
        ui::after(INSTALL, if with(|st| st.install.is_some()) { 500 } else { 2000 }, poll_install);
    });
}

fn install_finished(s: &Value) {
    with(|st| st.install = None);
    let list = |key: &str| -> Vec<String> { s["apps"].as_array().map(|a| a.iter().map(|x| x.s(key).to_string()).collect()).unwrap_or_default() };
    let names = list("name").join(", ");
    if !s.ok() {
        toast(&s.error_or("Couldn't install the app."), Tone::Bad);
    } else if s["opens"] == Value::Bool(false) {
        // Picked up by itself (an App Store download): it's in the library and Start menu now.
        toast(&format!("{names} was added to your apps."), Tone::Ok);
    } else {
        toast(&format!("{names} is installed and opening."), Tone::Ok);
        let ids = list("id");
        with(|st| st.busy.extend(ids.iter().cloned()));
        let key = OPENING + OPENED.replace(OPENED.get() + 1);
        ui::after(key, 8000, move || { with(|st| for id in &ids { st.busy.remove(id); }); render(); });
    }
    refresh_apps();
}

// ---------- right-click menu ----------
pub fn on_context_menu(list: Id, lp: LPARAM) {
    if !matches!(list, Id::Shelf | Id::SysGrid) { return; }
    let hwnd = h(list);
    unsafe {
        let mut at = POINT { x: lp as i16 as i32, y: (lp >> 16) as i16 as i32 };
        let index = if lp == -1 {   // from the keyboard: the app that has the focus
            let i = SendMessageW(hwnd, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) as i32;
            let mut r = rect(LVIR_ICON as i32, 0, 0, 0);
            SendMessageW(hwnd, LVM_GETITEMRECT, i as usize, &mut r as *mut _ as isize);
            at = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
            ClientToScreen(hwnd, &mut at);
            i
        } else {
            let mut hit: LVHITTESTINFO = std::mem::zeroed();
            hit.pt = at;
            ScreenToClient(hwnd, &mut hit.pt);
            SendMessageW(hwnd, LVM_HITTEST, 0, &mut hit as *mut _ as isize) as i32
        };
        let Some(t) = tile(list, index).filter(|t| t.what == What::App) else { return };
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, 1, ui::wide(&tr("Open")).as_ptr());
        AppendMenuW(menu, MF_STRING, 2, ui::wide(&tr("Uninstall")).as_ptr());
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, ui::main_window(), null());
        DestroyMenu(menu);
        match picked {
            1 => open_app(t.id, t.name),
            2 => ui::task(move || { api::post("/api/apps/remove", &t.id); t.name }, |name| { toast(&format!("Uninstalled {name}."), Tone::Ink); refresh_apps(); }),
            _ => {}
        }
    }
}

// ---------- the runtime's state ----------
fn status(s: &State) -> (Tone, String, Option<&'static str>) {
    if s.runtime == "ready" && !s.running.is_empty() { return (Tone::Ok, format!("Ready · {} open", s.running.len()), None); }
    if let Some((true, state, percent)) = &s.setup {
        return (Tone::Warn, if state == "downloading" { "Downloading macOS…".into() } else { format!("Installing the runtime · {}%", percent.round()) }, None);
    }
    let (tone, text, action) = match s.runtime.as_str() {
        "ready" => (Tone::Ok, "Ready", None),
        "waiting_for_guest" | "booting" | "starting" => (Tone::Warn, "Waking up…", None),
        "setup_attention" => (Tone::Bad, "macOS setup needs attention · save a diagnostic report in Settings", None),
        "stopping" => (Tone::Warn, "Going to sleep…", None),
        "paused" => (Tone::Faint, "Resting · apps open in a few seconds", None),
        "stopped" => (Tone::Faint, "Asleep · opening an app wakes it", None),
        "crashed" => (Tone::Bad, "The runtime stopped unexpectedly.", Some("Restart")),
        "not_installed" => (Tone::Bad, "The macOS runtime isn't installed yet.", Some("Set up now")),
        _ => (Tone::Faint, "Checking the runtime…", None),
    };
    (tone, text.into(), action)
}

fn render_status() {
    let (tone, text, action) = with(|s| status(s));
    if TONE.replace(tone) != tone { ui::ask_layout(); }
    ui::set_text(Id::Status, &text);
    if let Some(a) = action { ui::set_text(Id::StatusAction, a); }
    ui::show(Id::StatusAction, action.is_some());
    settings::show_runtime(tone, &text, awake());
}

pub fn refresh_apps() {
    ui::task(|| api::get("/api/apps"), |r| {
        let apps = r.as_ref().and_then(|v| v.as_array()).map(|a| a.iter().map(|x| App {
            id: x.s("id").into(), name: x.s("name").into(), version: x.s("version").into(), arm64: x.b("requires_arm64_translation"),
        }).collect()).unwrap_or_default();
        with(|s| s.apps = apps);
        render();
        load_icons();
    });
}

/// Answers overlap when wsmd is slow (macOS booting): only the newest question may write the state,
/// or an older answer arriving late puts back a runtime state or window list that's gone.
pub fn refresh_runtime() {
    let seq = with(|s| { s.runtime_seq += 1; s.runtime_seq });
    ui::task(|| Some((api::get("/api/vm/status")?, api::get("/api/provision/status")?, api::get("/api/windows")?)), move |r| {
        if with(|s| s.runtime_seq) != seq { return; }
        match r {
            Some((vm, setup, windows)) => {
                with(|s| {
                    s.runtime = if setup["vm_exists"] == Value::Bool(false) { "not_installed".into() } else { vm.s("state").into() };
                    s.setup = Some((setup.b("running"), setup.s("state").into(), setup.n("percent")));
                    s.running = windows.as_array().map(|a| a.iter().map(|w| w.s("title").to_string()).collect()).unwrap_or_default();
                });
                settings::show_memory(vm.n("working_set_mb"), vm.n("ram_mb"));
            }
            None => with(|s| s.runtime = "unknown".into()),
        }
        render_status();
        render();
    });
}

/// The runtime's disk speed matters more than anything else. Say so once if it's a hard disk.
fn check_storage() {
    ui::task(|| api::get("/api/system/storage"), |s| {
        let drive = s.s("drive").to_string();
        if drive.is_empty() { return; }
        settings::show_storage(&drive, s.s("bus"), s.b("slow"));
        if s.b("slow") && !SLOW_DISK_SAID.replace(true) {
            toast(&format!("Mac apps are on a hard disk ({drive}), so they'll start slowly. An SSD makes them start in seconds."), Tone::Ink);
        }
    });
}

/// Begins (again, after setup) to follow the service.
pub fn start() {
    fn runtime() { if view() != View::Setup { refresh_runtime(); ui::after(RUNTIME, 2500, runtime); } }
    // App Store apps can register between two looks at the install job.
    fn apps() { if view() != View::Setup { refresh_apps(); ui::after(APPS, 10000, apps); } }
    runtime();
    apps();
    poll_install();
    load_icons();
    check_storage();
    settings::start();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> App { App { id: id.into(), name: name.into(), version: "1".into(), arm64: false } }

    #[test]
    fn names_an_install_by_its_file() {
        assert_eq!(app_name_of("Cot Editor.DMG"), "Cot Editor");
        assert_eq!(app_name_of("v1.2"), "v1.2");
        assert_eq!(app_name_of(""), "App");
        assert_eq!(file_name("C:\\x\\a.dmg"), "a.dmg");
        assert_eq!(url_encode("com.a b/ü"), "com.a%20b%2F%C3%BC");
    }

    #[test]
    fn the_shelf_offers_what_is_missing() {
        let mut s = State { apps: vec![app("org.x", "X"), app("com.apple.Notes", "Notes"), app("com.apple.Safari", "Safari")], ..Default::default() };
        let kinds = |s: &State| shelf_tiles(s).into_iter().map(|t| t.what).collect::<Vec<_>>();
        assert_eq!(kinds(&s), [What::App, What::App, What::Folder, What::Suggest(1), What::Add]);
        s.install = Some(Install { percent: 5, stage: "".into(), file: "App Store.app".into() });
        assert_eq!(kinds(&s), [What::App, What::App, What::Folder, What::Installing(5), What::Add]);
        assert_eq!(grid_tiles(&s).iter().filter(|t| t.what == What::App).count(), 1);
        assert_eq!(grid_tiles(&s).len(), 38);
    }

    #[test]
    fn a_tile_says_what_its_app_does() {
        let mut s = State { apps: vec![app("org.x", "X")], ..Default::default() };
        s.running.insert("X".into());
        assert_eq!(shelf_tiles(&s)[0].note, "Open");
        s.busy.insert("org.x".into());
        let t = &shelf_tiles(&s)[0];
        assert_eq!((t.note.as_str(), t.busy, t.running), ("Opening…", true, false));
    }

    #[test]
    fn status_follows_the_runtime() {
        let mut s = State { runtime: "ready".into(), ..Default::default() };
        assert_eq!(status(&s).1, "Ready");
        s.running.insert("X".into());
        s.setup = Some((true, "".into(), 41.6));
        assert_eq!(status(&s).1, "Ready · 1 open");
        s.runtime = "crashed".into();
        assert_eq!(status(&s).1, "Installing the runtime · 42%");
        s.setup = None;
        assert_eq!(status(&s).2, Some("Restart"));
    }
}
