//! Real Win32 controls in panes: created once, translated, themed, and placed by each view's layout.
//! Buttons, switches and lists stay standard controls (keyboard and screen readers work by
//! themselves); only their look is custom-drawn.
//! Nothing here holds a borrow of its state while calling a window: messages come back in.
use crate::draw::{self, center, height, inset, rect, rgb, width, Canvas};
use crate::i18n::{self, tr};
use crate::Id;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_CALL: u32 = WM_APP + 1;     // lparam: a Box<Call> to run on the window's thread
pub const WM_LAYOUT: u32 = WM_APP + 2;
// Static control styles, which windows-sys keeps elsewhere.
const SS_CENTER: u32 = 1;
const SS_NOPREFIX: u32 = 0x80;

pub fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

// ---------- look ----------
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Font { Small, Body, Strong, Title, Heading, Big, Glyph, BigGlyph }
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone { Ink, Soft, Faint, Accent, Ok, Warn, Bad }

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool, pub contrast: bool,
    pub bg: COLORREF, pub card: COLORREF, pub line: COLORREF, pub hover: COLORREF, pub control: COLORREF,
    pub ink: COLORREF, pub soft: COLORREF, pub faint: COLORREF,
    pub accent: COLORREF, pub accent_soft: COLORREF, pub brand1: COLORREF, pub brand2: COLORREF, pub on_brand: COLORREF,
    pub ok: COLORREF, pub warn: COLORREF, pub bad: COLORREF,
}

impl Palette {
    pub fn tone(&self, t: Tone) -> COLORREF {
        match t {
            Tone::Ink => self.ink, Tone::Soft => self.soft, Tone::Faint => self.faint, Tone::Accent => self.accent,
            Tone::Ok => self.ok, Tone::Warn => self.warn, Tone::Bad => self.bad,
        }
    }
}

const DARK: Palette = Palette {
    dark: true, contrast: false,
    bg: rgb(16, 18, 26), card: rgb(29, 33, 48), line: rgb(52, 57, 74), hover: rgb(43, 48, 66), control: rgb(38, 43, 60),
    ink: rgb(243, 245, 251), soft: rgb(169, 177, 196), faint: rgb(134, 143, 164),
    accent: rgb(111, 151, 255), accent_soft: rgb(40, 51, 82), brand1: rgb(49, 86, 255), brand2: rgb(20, 145, 200), on_brand: rgb(255, 255, 255),
    ok: rgb(58, 214, 154), warn: rgb(243, 180, 79), bad: rgb(255, 139, 120),
};
const LIGHT: Palette = Palette {
    dark: false, contrast: false,
    bg: rgb(243, 245, 250), card: rgb(255, 255, 255), line: rgb(214, 219, 230), hover: rgb(232, 236, 245), control: rgb(250, 251, 254),
    ink: rgb(16, 19, 26), soft: rgb(76, 84, 102), faint: rgb(98, 106, 124),
    accent: rgb(47, 92, 245), accent_soft: rgb(224, 232, 254), brand1: rgb(49, 86, 255), brand2: rgb(16, 128, 184), on_brand: rgb(255, 255, 255),
    ok: rgb(14, 130, 85), warn: rgb(150, 94, 0), bad: rgb(190, 45, 24),
};

fn system_palette() -> Palette {
    let mut hc: HIGHCONTRASTW = unsafe { std::mem::zeroed() };
    hc.cbSize = size_of::<HIGHCONTRASTW>() as u32;
    unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, &mut hc as *mut _ as _, 0) };
    if hc.dwFlags & HCF_HIGHCONTRASTON != 0 {
        let c = |i| unsafe { GetSysColor(i) };
        let (bg, ink, hot) = (c(COLOR_WINDOW), c(COLOR_WINDOWTEXT), c(COLOR_HOTLIGHT));
        return Palette {
            dark: bg & 0xff < 128, contrast: true, bg, card: bg, line: ink, hover: bg, control: bg, ink, soft: ink, faint: ink,
            accent: hot, accent_soft: bg, brand1: c(COLOR_HIGHLIGHT), brand2: c(COLOR_HIGHLIGHT), on_brand: c(COLOR_HIGHLIGHTTEXT),
            ok: ink, warn: ink, bad: ink,
        };
    }
    let light = reg_dword("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", "AppsUseLightTheme").unwrap_or(1);
    if light == 0 { DARK } else { LIGHT }
}

fn reg_dword(key: &str, value: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    let rc = unsafe { RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(value).as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut _ as _, &mut n) };
    (rc == 0).then_some(v)
}

// ---------- state of the window's thread ----------
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Text(Font, Tone), Centered(Font, Tone),
    Push, Primary, Quiet, Link, Nav(char), Glyph(char), Switch, Check, Choice,
    Combo, Edit, List,
}

#[derive(Clone)]
struct Ctl { id: Id, kind: Kind, src: String, tip: String, card: bool, shown: bool }

/// Painted parts of a pane, behind its controls. Positions are in the pane's content, before scrolling.
#[derive(Clone)]
pub enum Deco {
    Card(RECT), Line(RECT), Panel(RECT), Logo(RECT),
    Dot(RECT, Tone), Meter(RECT, u32),
    Glyph(RECT, char, Tone), Tile(RECT, char),
    Notice(RECT, bool),                 // a warning, or (true) an error
    Ring(RECT, u32, bool, u32),         // percent, unknown length, turn
    Step(RECT, usize, i32),             // number; -1 to come, 0 current, 1 done
}

impl PartialEq for Deco {
    fn eq(&self, other: &Deco) -> bool {
        let key = |d: &Deco| {
            let (r, a, b, c) = match d {
                Deco::Card(r) => (r, 0, 0, 0), Deco::Line(r) => (r, 1, 0, 0), Deco::Panel(r) => (r, 2, 0, 0), Deco::Logo(r) => (r, 3, 0, 0),
                Deco::Dot(r, t) => (r, 4, *t as u32, 0), Deco::Meter(r, p) => (r, 5, *p, 0),
                Deco::Glyph(r, g, t) => (r, 6, *g as u32, *t as u32), Deco::Tile(r, g) => (r, 7, *g as u32, 0),
                Deco::Notice(r, bad) => (r, 8, *bad as u32, 0),
                Deco::Ring(r, p, unknown, turn) => (r, 9, *p, if *unknown { 1 + *turn } else { 0 }),
                Deco::Step(r, n, state) => (r, 10, *n as u32, *state as u32),
            };
            (r.left, r.top, r.right, r.bottom, a, b, c)
        };
        key(self) == key(other)
    }
}

#[derive(Default)]
struct Pane { scroll: i32, content: i32, decos: Vec<Deco> }

type Call = Box<dyn FnOnce() + Send>;

thread_local! {
    static MAIN: Cell<HWND> = const { Cell::new(null_mut()) };
    static TIPS: Cell<HWND> = const { Cell::new(null_mut()) };
    static DPI: Cell<i32> = const { Cell::new(96) };
    static PAL: Cell<Palette> = const { Cell::new(DARK) };
    static FONTS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static CTLS: RefCell<HashMap<isize, Ctl>> = RefCell::new(HashMap::new());
    static IDS: RefCell<HashMap<Id, isize>> = RefCell::new(HashMap::new());
    static PANES: RefCell<HashMap<isize, Pane>> = RefCell::new(HashMap::new());
    static VALUES: RefCell<HashMap<Id, Vec<(String, String)>>> = RefCell::new(HashMap::new());
    static TIMERS: RefCell<HashMap<usize, Box<dyn FnOnce()>>> = RefCell::new(HashMap::new());
    static LAYOUT_ASKED: Cell<bool> = const { Cell::new(false) };
    static LOGO: RefCell<Option<(i32, draw::Picture)>> = const { RefCell::new(None) };
}

pub fn main_window() -> HWND { MAIN.get() }
pub fn pal() -> Palette { PAL.get() }
pub fn dp(v: i32) -> i32 { (v * DPI.get() + 48) / 96 }
pub fn font(f: Font) -> HFONT { FONTS.with_borrow(|v| v[f as usize]) as HFONT }
pub fn h(id: Id) -> HWND { IDS.with_borrow(|m| m.get(&id).copied().unwrap_or(0)) as HWND }
pub fn id_of(hwnd: HWND) -> Id { CTLS.with_borrow(|m| m.get(&(hwnd as isize)).map_or(Id::None, |c| c.id)) }

pub fn set_dpi(dpi: i32) {
    DPI.set(dpi);
    let make = |size: f32, weight: u32, face: &str| unsafe {
        CreateFontW(-(size * dpi as f32 / 96.0).round() as i32, 0, 0, 0, weight as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0,
                    CLEARTYPE_QUALITY as u32, 0, wide(face).as_ptr()) as isize
    };
    // Windows 11 has the variable faces; Windows 10 the older ones.
    let pick = |new: &'static str, old: &'static str| if font_exists(new) { new } else { old };
    let (text, display) = (pick("Segoe UI Variable Text", "Segoe UI"), pick("Segoe UI Variable Display", "Segoe UI"));
    let glyphs = pick("Segoe Fluent Icons", "Segoe MDL2 Assets");
    let fonts = vec![make(12.5, 400, text), make(14.0, 400, text), make(14.0, 600, text), make(30.0, 700, display),
                     make(22.0, 600, display), make(34.0, 700, display), make(16.0, 400, glyphs), make(26.0, 400, glyphs)];
    let old = FONTS.replace(fonts);
    let all: Vec<(isize, Kind)> = CTLS.with_borrow(|m| m.iter().map(|(h, c)| (*h, c.kind)).collect());
    for (hwnd, kind) in all { apply_font(hwnd as HWND, kind); }
    for f in old { unsafe { DeleteObject(f as HGDIOBJ) }; }
}

fn apply_font(hwnd: HWND, kind: Kind) {
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, font(font_of(kind)) as usize, 1);
        if kind == Kind::Combo { SendMessageW(hwnd, CB_SETITEMHEIGHT, usize::MAX, dp(26) as isize); }   // as tall as the buttons beside it
    }
}

fn font_exists(face: &str) -> bool {
    let name = wide(face);
    let mut got = [0u16; 64];
    unsafe {
        let f = CreateFontW(-14, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, 0, 0, name.as_ptr());
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, f as _);
        let n = GetTextFaceW(dc, got.len() as i32, got.as_mut_ptr());
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        DeleteObject(f as _);
        got[..(n.max(1) - 1) as usize] == name[..name.len() - 1]
    }
}

fn font_of(kind: Kind) -> Font {
    match kind {
        Kind::Text(f, _) | Kind::Centered(f, _) => f,
        Kind::Glyph(_) => Font::Glyph,
        Kind::Push | Kind::Primary | Kind::Quiet | Kind::Nav(_) => Font::Strong,
        _ => Font::Body,
    }
}

// ---------- theme ----------
/// Reads Windows' colours and applies them to the window and everything in it.
pub fn apply_theme() {
    let p = system_palette();
    PAL.set(p);
    unsafe {
        // Dark menus and scroll bars: exported by number only, since Windows 10 1903 (build 18362).
        let build = reg_build();
        let ux = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if build >= 18362 && !ux.is_null() {
            if let Some(f) = GetProcAddress(ux, 135 as *const u8) {   // SetPreferredAppMode: 2 dark, 3 light
                std::mem::transmute::<_, unsafe extern "system" fn(i32) -> i32>(f)(if p.dark { 2 } else { 3 });
            }
            if let Some(f) = GetProcAddress(ux, 136 as *const u8) {   // FlushMenuThemes
                std::mem::transmute::<_, unsafe extern "system" fn()>(f)();
            }
        }
        let (dark, caption, text) = (p.dark as i32, p.bg, p.ink);
        let m = MAIN.get();
        DwmSetWindowAttribute(m, 20, &dark as *const _ as _, 4);
        if !p.contrast {
            DwmSetWindowAttribute(m, 35, &caption as *const _ as _, 4);
            DwmSetWindowAttribute(m, 36, &text as *const _ as _, 4);
        }
        let all: Vec<(isize, Kind)> = CTLS.with_borrow(|m| m.iter().map(|(h, c)| (*h, c.kind)).collect());
        for (hwnd, kind) in all { theme(hwnd as HWND, kind); }
        for pane in PANES.with_borrow(|m| m.keys().copied().collect::<Vec<_>>()) { theme(pane as HWND, Kind::List); }
        theme(TIPS.get(), Kind::List);
        RedrawWindow(m, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
}

fn reg_build() -> u32 {
    let (mut buf, mut n) = ([0u16; 16], 32u32);
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").as_ptr(), wide("CurrentBuildNumber").as_ptr(),
                     RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as _, &mut n);
    }
    String::from_utf16_lossy(&buf).trim_end_matches('\0').parse().unwrap_or(0)
}

fn theme(hwnd: HWND, kind: Kind) {
    let p = pal();
    unsafe {
        let name = match (kind, p.dark && !p.contrast) {
            (Kind::Combo | Kind::Edit, true) => "DarkMode_CFD",
            (_, true) => "DarkMode_Explorer",
            (Kind::Combo | Kind::Edit, false) => "CFD",
            (_, false) => "Explorer",
        };
        if matches!(kind, Kind::Combo | Kind::Edit | Kind::List) { SetWindowTheme(hwnd, wide(name).as_ptr(), null()); }
        if matches!(kind, Kind::List) && CTLS.with_borrow(|m| m.contains_key(&(hwnd as isize))) {
            SendMessageW(hwnd, LVM_SETBKCOLOR, 0, p.bg as isize);
        }
    }
}

// ---------- controls ----------
fn announced(kind: Kind, src: &str) -> String {
    match kind {
        Kind::Choice => src.split(i18n::SEP).map(tr).collect::<Vec<_>>().join(", "),
        Kind::Text(..) | Kind::Centered(..) | Kind::Edit | Kind::List => tr(src),
        _ => tr(src).replace('&', "&&"),
    }
}

/// Creates a control. Tab order and what a screen reader calls the next field follow the order of
/// creation, so a field's title comes right before it.
pub fn create(pane: HWND, id: Id, kind: Kind, src: &str, card: bool) -> HWND {
    let button = |style: i32| (WC_BUTTONW, WS_TABSTOP | WS_GROUP | BS_NOTIFY as u32 | style as u32);
    let radio = BS_AUTORADIOBUTTON as u32 | BS_NOTIFY as u32;
    let previous = unsafe { GetWindow(GetWindow(pane, GW_CHILD), GW_HWNDLAST) };
    let same_group = CTLS.with_borrow(|m| m.get(&(previous as isize)).is_some_and(|c| std::mem::discriminant(&c.kind) == std::mem::discriminant(&kind)));
    let (class, style) = match kind {
        Kind::Text(..) => (WC_STATICW, SS_NOPREFIX | WS_GROUP),
        Kind::Centered(..) => (WC_STATICW, SS_NOPREFIX | SS_CENTER | WS_GROUP),
        Kind::Push | Kind::Primary | Kind::Quiet | Kind::Link | Kind::Glyph(_) => button(BS_PUSHBUTTON),
        Kind::Switch => button(BS_CHECKBOX),
        Kind::Check => button(BS_AUTOCHECKBOX),
        Kind::Nav(_) | Kind::Choice => (WC_BUTTONW, radio | if same_group { 0 } else { WS_GROUP | WS_TABSTOP }),
        Kind::Combo => (WC_COMBOBOXW, WS_TABSTOP | WS_GROUP | WS_VSCROLL | (CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32),
        Kind::Edit => (WC_EDITW, WS_TABSTOP | WS_GROUP | (ES_AUTOHSCROLL | ES_PASSWORD) as u32),
        Kind::List => (WC_LISTVIEWW, WS_TABSTOP | WS_GROUP | LVS_ICON | LVS_SINGLESEL | LVS_AUTOARRANGE | LVS_SHOWSELALWAYS | LVS_NOLABELWRAP),
    };
    let ex = if kind == Kind::Edit { WS_EX_CLIENTEDGE } else { 0 };
    let hwnd = unsafe {
        CreateWindowExW(ex, class, wide(&announced(kind, src)).as_ptr(), WS_CHILD | WS_CLIPSIBLINGS | style, 0, 0, 0, 0, pane, null_mut(),
                        GetModuleHandleW(null()), null())
    };
    CTLS.with_borrow_mut(|m| m.insert(hwnd as isize, Ctl { id, kind, src: src.into(), tip: String::new(), card, shown: true }));
    if id != Id::None { IDS.with_borrow_mut(|m| m.insert(id, hwnd as isize)); }
    apply_font(hwnd, kind);
    theme(hwnd, kind);
    hwnd
}

pub fn destroy_children(pane: HWND) {
    unsafe {
        let mut c = GetWindow(pane, GW_CHILD);
        while !c.is_null() {
            let next = GetWindow(c, GW_HWNDNEXT);
            if let Some(ctl) = CTLS.with_borrow_mut(|m| m.remove(&(c as isize))) { IDS.with_borrow_mut(|m| m.remove(&ctl.id)); }
            DestroyWindow(c);
            c = next;
        }
    }
    PANES.with_borrow_mut(|m| m.insert(pane as isize, Pane::default()));
}

/// Sets a control's English text; it shows translated.
pub fn set_text(id: Id, src: &str) {
    let hwnd = h(id);
    let changed = CTLS.with_borrow_mut(|m| {
        let c = m.get_mut(&(hwnd as isize))?;
        (c.src != src).then(|| { c.src = src.into(); c.kind })
    });
    if let Some(kind) = changed {
        unsafe { SetWindowTextW(hwnd, wide(&announced(kind, src)).as_ptr()); InvalidateRect(hwnd, null(), 1); }
        ask_layout();
    }
}

pub fn set_tone(hwnd: HWND, tone: Tone) {
    let changed = CTLS.with_borrow_mut(|m| match m.get_mut(&(hwnd as isize)).map(|c| &mut c.kind) {
        Some(Kind::Text(_, t)) if *t != tone => { *t = tone; true }
        _ => false,
    });
    if changed { unsafe { InvalidateRect(hwnd, null(), 1) }; }
}

/// Shows or hides a control; hiding a settings row's title hides the row.
pub fn show(id: Id, on: bool) {
    let hwnd = h(id) as isize;
    if CTLS.with_borrow_mut(|m| m.get_mut(&hwnd).is_some_and(|c| std::mem::replace(&mut c.shown, on) != on)) { ask_layout(); }
}
pub fn shown(id: Id) -> bool { is_shown(h(id)) }
pub fn is_shown(hwnd: HWND) -> bool { CTLS.with_borrow(|m| m.get(&(hwnd as isize)).is_some_and(|c| c.shown)) }

pub fn enable(id: Id, on: bool) {
    unsafe {
        let hwnd = h(id);
        // A disabled control would keep the keyboard focus and every key pressed after it.
        if !on && windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == hwnd { SendMessageW(MAIN.get(), WM_NEXTDLGCTL, 0, 0); }
        EnableWindow(hwnd, on as i32);
        InvalidateRect(hwnd, null(), 0);
    }
}

pub fn checked(id: Id) -> bool { is_checked(h(id)) }
fn is_checked(hwnd: HWND) -> bool { unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) == BST_CHECKED as isize } }
pub fn check(id: Id, on: bool) {
    if checked(id) != on { unsafe { SendMessageW(h(id), BM_SETCHECK, on as usize, 0); InvalidateRect(h(id), null(), 0); } }
}

pub fn set_tip(id: Id, src: &str) {
    let hwnd = h(id);
    CTLS.with_borrow_mut(|m| if let Some(c) = m.get_mut(&(hwnd as isize)) { c.tip = src.into() });
    let mut text = wide(&tr(src));
    let mut info: TTTOOLINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<TTTOOLINFOW>() as u32;
    info.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
    info.hwnd = MAIN.get();
    info.uId = hwnd as usize;
    info.lpszText = text.as_mut_ptr();
    unsafe {
        SendMessageW(TIPS.get(), TTM_ADDTOOLW, 0, &info as *const _ as isize);
        SendMessageW(TIPS.get(), TTM_UPDATETIPTEXTW, 0, &info as *const _ as isize);
    }
}

pub fn window_text(id: Id) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h(id), buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Fills a drop-down with (value, English label) pairs and picks one.
pub fn set_choices(id: Id, choices: &[(String, String)], selected: &str) {
    if VALUES.with_borrow(|m| m.get(&id).is_none_or(|v| v != choices)) {
        VALUES.with_borrow_mut(|m| m.insert(id, choices.to_vec()));
        fill(id);
        ask_layout();
    }
    choose(id, selected);
}
fn fill(id: Id) {
    let labels: Vec<String> = VALUES.with_borrow(|m| m.get(&id).map(|v| v.iter().map(|c| tr(&c.1)).collect())).unwrap_or_default();
    unsafe {
        SendMessageW(h(id), CB_RESETCONTENT, 0, 0);
        for label in labels { SendMessageW(h(id), CB_ADDSTRING, 0, wide(&label).as_ptr() as isize); }
    }
}
pub fn choose(id: Id, value: &str) {
    let at = VALUES.with_borrow(|m| m.get(&id).and_then(|v| v.iter().position(|x| x.0 == value))).map_or(-1, |i| i as isize);
    unsafe { SendMessageW(h(id), CB_SETCURSEL, at as usize, 0) };
}
pub fn chosen(id: Id) -> String {
    let at = unsafe { SendMessageW(h(id), CB_GETCURSEL, 0, 0) };
    VALUES.with_borrow(|m| m.get(&id).and_then(|v| v.get(at as usize).map(|c| c.0.clone()))).unwrap_or_default()
}

/// Shows every text again, in the language picked now.
pub fn retranslate() {
    let all: Vec<(isize, Ctl)> = CTLS.with_borrow(|m| m.iter().map(|(h, c)| (*h, c.clone())).collect());
    for (hwnd, c) in all {
        if c.kind == Kind::Combo {
            let picked = chosen(c.id);
            fill(c.id);
            choose(c.id, &picked);
        } else if c.kind != Kind::Edit {   // what's typed isn't ours to translate
            unsafe { SetWindowTextW(hwnd as HWND, wide(&announced(c.kind, &c.src)).as_ptr()); InvalidateRect(hwnd as HWND, null(), 1); }
        }
        if !c.tip.is_empty() { set_tip(c.id, &c.tip); }
    }
    ask_layout();
}

// ---------- work off the window's thread ----------
/// Runs `work` on its own thread, then `done` with its result back on the window's thread.
pub fn task<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + Send + 'static) {
    let main = MAIN.get() as isize;
    std::thread::spawn(move || {
        let result = work();
        post(main, Box::new(move || done(result)));
    });
}

pub fn post(main: isize, call: Call) {
    let p = Box::into_raw(Box::new(call));
    if unsafe { PostMessageW(main as HWND, WM_CALL, 0, p as isize) } == 0 { drop(unsafe { Box::from_raw(p) }); }
}

pub fn run_call(lparam: isize) { (unsafe { Box::from_raw(lparam as *mut Call) })(); }

/// Runs `f` once after `ms`; asking again for the same key replaces the earlier one.
pub fn after(key: usize, ms: u32, f: impl FnOnce() + 'static) {
    TIMERS.with_borrow_mut(|m| m.insert(key, Box::new(f)));
    unsafe { SetTimer(MAIN.get(), key, ms, None) };
}
pub fn cancel(key: usize) {
    TIMERS.with_borrow_mut(|m| m.remove(&key));
    unsafe { KillTimer(MAIN.get(), key) };
}
pub fn on_timer(key: usize) {
    unsafe { KillTimer(MAIN.get(), key) };
    if let Some(f) = TIMERS.with_borrow_mut(|m| m.remove(&key)) { f(); }
}

pub fn ask(text: &str) -> bool {
    unsafe { MessageBoxW(MAIN.get(), wide(&tr(text)).as_ptr(), wide("WSM").as_ptr(), MB_OKCANCEL | MB_ICONQUESTION) == IDOK }
}

// ---------- layout ----------
pub fn ask_layout() {
    if !LAYOUT_ASKED.replace(true) { unsafe { PostMessageW(MAIN.get(), WM_LAYOUT, 0, 0) }; }
}
pub fn layout_started() { LAYOUT_ASKED.set(false); }

/// Places a pane's controls. What isn't placed is hidden.
pub struct Layout { pane: HWND, scroll: i32, pub w: i32, pub h: i32, pub y: i32, placed: Vec<HWND>, decos: Vec<Deco> }

impl Layout {
    pub fn new(pane: HWND) -> Layout {
        let mut r = rect(0, 0, 0, 0);
        unsafe { GetWindowRect(pane, &mut r) };   // with the scroll bar, so its coming and going moves nothing
        let scroll = PANES.with_borrow(|m| m.get(&(pane as isize)).map_or(0, |p| p.scroll));
        Layout { pane, scroll, w: width(&r), h: height(&r), y: 0, placed: Vec::new(), decos: Vec::new() }
    }

    pub fn deco(&mut self, d: Deco) { self.decos.push(d); }
    pub fn decos_len(&self) -> usize { self.decos.len() }
    /// Under those added since `at`.
    pub fn deco_at(&mut self, at: usize, d: Deco) { self.decos.insert(at, d); }

    pub fn put(&mut self, hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
        let r = rect(x, y - self.scroll, w, h);
        let combo = CTLS.with_borrow(|m| m.get(&(hwnd as isize)).is_some_and(|c| c.kind == Kind::Combo));
        unsafe {
            let mut now = rect(0, 0, 0, 0);
            GetWindowRect(hwnd, &mut now);
            MapWindowPoints(null_mut(), self.pane, &mut now as *mut _ as _, 2);
            let same = now.left == r.left && now.top == r.top && now.right == r.right && (combo || now.bottom == r.bottom);
            if !same {
                // A drop-down's height is that of its open list.
                SetWindowPos(hwnd, null_mut(), r.left, r.top, w, if combo { dp(320) } else { h }, SWP_NOZORDER | SWP_NOACTIVATE);
                InvalidateRect(hwnd, null(), 1);
            }
        }
        self.placed.push(hwnd);
    }

    /// A text wrapped at `w`; returns its height.
    pub fn text(&mut self, hwnd: HWND, x: i32, y: i32, w: i32) -> i32 {
        let (_, th) = size_of_text(hwnd, w);
        self.put(hwnd, x, y, w, th);
        th
    }

    /// Controls from `x` on, wrapping at the pane's edge `right`; returns the height used.
    pub fn row(&mut self, controls: &[HWND], x: i32, y: i32, right: i32) -> i32 {
        if let [c] = controls {   // a text alone wraps, and takes no room while it's empty
            let text = CTLS.with_borrow(|m| m.get(&(*c as isize)).filter(|c| matches!(c.kind, Kind::Text(..))).map(|c| c.shown && !c.src.is_empty()));
            if let Some(on) = text { return if on { self.text(*c, x, y, right - x) } else { 0 }; }
        }
        let (mut cx, mut cy, mut line) = (x, y, 0);
        for &c in controls.iter().filter(|c| is_shown(**c)) {
            let (w, hh) = natural_size(c);
            if cx > x && cx + w > right { cx = x; cy += line + dp(8); line = 0; }
            let text = CTLS.with_borrow(|m| matches!(m.get(&(c as isize)).map(|c| c.kind), Some(Kind::Text(..))));
            self.put(c, cx, cy + if text { (dp(32) - hh) / 2 } else { 0 }, w, hh);
            cx += w + dp(8);
            line = line.max(if text { dp(32) } else { hh });
        }
        cy + line - y
    }

    pub fn finish(self) {
        let pane = self.pane;
        unsafe {
            let mut c = GetWindow(pane, GW_CHILD);
            while !c.is_null() {
                let on = self.placed.contains(&c);
                if on != (GetWindowLongW(c, GWL_STYLE) as u32 & WS_VISIBLE != 0) { ShowWindow(c, if on { SW_SHOWNA } else { SW_HIDE }); }
                c = GetWindow(c, GW_HWNDNEXT);
            }
        }
        let content = self.y;
        let changed = PANES.with_borrow_mut(|m| {
            let p = m.entry(pane as isize).or_default();
            p.content = content;
            let changed = p.decos != self.decos;
            p.decos = self.decos;
            changed
        });
        if changed { unsafe { InvalidateRect(pane, null(), 1) }; }
        scroll_to(pane, self.scroll);
    }
}

fn size_of_text(hwnd: HWND, w: i32) -> (i32, i32) {
    let Some((kind, src)) = CTLS.with_borrow(|m| m.get(&(hwnd as isize)).map(|c| (c.kind, c.src.clone()))) else { return (0, 0) };
    draw::measure(&tr(&src), font(font_of(kind)), w)
}

/// The size a control asks for by itself.
pub fn natural_size(hwnd: HWND) -> (i32, i32) {
    let Some(kind) = CTLS.with_borrow(|m| m.get(&(hwnd as isize)).map(|c| c.kind)) else { return (0, 0) };
    let (w, th) = size_of_text(hwnd, 0);
    match kind {
        Kind::Text(..) | Kind::Centered(..) => (w, th),
        Kind::Link => (w + dp(4), th + dp(4)),
        Kind::Glyph(_) => (dp(36), dp(36)),
        Kind::Switch => (dp(48), dp(28)),
        Kind::Check => (w + dp(32), dp(28)),
        Kind::Edit => (dp(260), draw::measure("X", font(Font::Body), 0).1 + dp(11)),
        Kind::Combo => {
            let id = id_of(hwnd);
            let n = VALUES.with_borrow(|m| m.get(&id).map_or(0, |v| v.len()));
            let mut widest = 0;
            for i in 0..n {
                let mut buf = [0u16; 128];
                let len = unsafe { SendMessageW(hwnd, CB_GETLBTEXT, i, buf.as_mut_ptr() as isize) };
                widest = widest.max(draw::measure(&String::from_utf16_lossy(&buf[..len.max(0) as usize]), font(Font::Body), 0).0);
            }
            (widest + dp(44), dp(32))
        }
        _ => (w + dp(34), dp(34)),
    }
}

fn scroll_to(pane: HWND, to: i32) {
    let mut client = rect(0, 0, 0, 0);
    unsafe { GetClientRect(pane, &mut client) };
    let page = height(&client);
    let (from, content) = PANES.with_borrow(|m| m.get(&(pane as isize)).map_or((0, 0), |p| (p.scroll, p.content)));
    let to = to.clamp(0, (content - page).max(0));
    PANES.with_borrow_mut(|m| if let Some(p) = m.get_mut(&(pane as isize)) { p.scroll = to });
    unsafe {
        if to != from {
            ScrollWindowEx(pane, 0, from - to, null(), null(), null_mut(), null_mut(), SW_SCROLLCHILDREN | SW_INVALIDATE | SW_ERASE);
        }
        if GetWindowLongW(pane, GWL_STYLE) as u32 & WS_CLIPCHILDREN != 0 {
            let si = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE | SIF_POS, nMin: 0, nMax: (content - 1).max(0),
                                  nPage: page as u32, nPos: to, nTrackPos: 0 };
            SetScrollInfo(pane, SB_VERT, &si, 1);
        }
    }
}
pub fn scroll_top(pane: HWND) { scroll_to(pane, 0); }

/// The keyboard moved to a control: bring it into view.
fn reveal(pane: HWND, control: HWND) {
    unsafe {
        let (mut r, mut c) = (rect(0, 0, 0, 0), rect(0, 0, 0, 0));
        GetWindowRect(control, &mut r);
        MapWindowPoints(null_mut(), pane, &mut r as *mut _ as _, 2);
        GetClientRect(pane, &mut c);
        let scroll = PANES.with_borrow(|m| m.get(&(pane as isize)).map_or(0, |p| p.scroll));
        if r.top < 0 { scroll_to(pane, scroll + r.top - dp(24)); }
        else if r.bottom > c.bottom { scroll_to(pane, scroll + r.bottom - c.bottom + dp(24)); }
    }
}

// ---------- panes ----------
pub fn register_classes() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES };
        InitCommonControlsEx(&icc);
        for (name, f) in [("WsmPane", pane_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT), ("WsmToast", toast_proc)] {
            let name = wide(name);
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(f);
            wc.hInstance = GetModuleHandleW(null());
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            wc.lpszClassName = name.as_ptr();
            RegisterClassExW(&wc);
        }
    }
}

pub fn attach(main: HWND) {
    MAIN.set(main);
    unsafe {
        TIPS.set(CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, null(), WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, CW_USEDEFAULT, CW_USEDEFAULT,
                                 CW_USEDEFAULT, CW_USEDEFAULT, main, null_mut(), GetModuleHandleW(null()), null()));
        SendMessageW(TIPS.get(), TTM_SETMAXTIPWIDTH, 0, dp(360) as isize);
    }
}

pub fn create_pane(name: &str) -> HWND {
    let pane = unsafe {
        CreateWindowExW(WS_EX_CONTROLPARENT, wide("WsmPane").as_ptr(), wide(name).as_ptr(), WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                        0, 0, 0, 0, MAIN.get(), null_mut(), GetModuleHandleW(null()), null())
    };
    PANES.with_borrow_mut(|m| m.insert(pane as isize, Pane::default()));
    theme(pane, Kind::List);
    pane
}

pub fn place_pane(pane: HWND, r: Option<RECT>) {
    unsafe {
        match r {
            Some(r) => { SetWindowPos(pane, null_mut(), r.left, r.top, width(&r), height(&r), SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW); }
            None => { ShowWindow(pane, SW_HIDE); }
        }
    }
}

unsafe extern "system" fn pane_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = pal();
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => { paint_pane(hwnd); 0 }
        WM_COMMAND if lp != 0 => {
            let code = (wp >> 16) as u32;
            // Buttons, drop-downs and text fields each have their own number for "got the focus".
            if code == BN_SETFOCUS || code == CBN_SETFOCUS || code == EN_SETFOCUS { reveal(hwnd, lp as HWND); }
            crate::on_command(id_of(lp as HWND), code);
            0
        }
        WM_NOTIFY => {
            let n = &*(lp as *const NMHDR);
            let kind = CTLS.with_borrow(|m| m.get(&(n.hwndFrom as isize)).map(|c| c.kind));
            match kind {
                Some(Kind::List) => crate::library::on_list(id_of(n.hwndFrom), lp),
                Some(_) if n.code == NM_CUSTOMDRAW => draw_button(&*(lp as *const NMCUSTOMDRAW)),
                _ => 0,
            }
        }
        WM_CONTEXTMENU => { crate::library::on_context_menu(id_of(wp as HWND), lp); 0 }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let (kind, card) = CTLS.with_borrow(|m| m.get(&lp).map_or((Kind::Edit, false), |c| (c.kind, c.card)));
            let (bg, ink) = match kind {
                Kind::Text(_, t) | Kind::Centered(_, t) => (if card { p.card } else { p.bg }, p.tone(t)),
                Kind::Edit | Kind::Combo => (p.control, p.ink),
                _ => (if card { p.card } else { p.bg }, p.ink),
            };
            let dc = wp as HDC;
            SetTextColor(dc, ink);
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_VSCROLL => {
            let mut si: SCROLLINFO = std::mem::zeroed();
            si.cbSize = size_of::<SCROLLINFO>() as u32;
            si.fMask = SIF_ALL;
            GetScrollInfo(hwnd, SB_VERT, &mut si);
            let to = match (wp & 0xffff) as i32 {
                SB_LINEUP => si.nPos - dp(40), SB_LINEDOWN => si.nPos + dp(40),
                SB_PAGEUP => si.nPos - si.nPage as i32, SB_PAGEDOWN => si.nPos + si.nPage as i32,
                SB_THUMBTRACK | SB_THUMBPOSITION => si.nTrackPos,
                SB_TOP => 0, SB_BOTTOM => si.nMax, _ => si.nPos,
            };
            scroll_to(hwnd, to);
            0
        }
        WM_MOUSEWHEEL => {
            let scroll = PANES.with_borrow(|m| m.get(&(hwnd as isize)).map_or(0, |p| p.scroll));
            scroll_to(hwnd, scroll - (wp >> 16) as i16 as i32 * dp(96) / WHEEL_DELTA as i32);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Paints off the screen first, so nothing flickers.
unsafe fn buffered(hwnd: HWND, f: impl FnOnce(HDC, &RECT)) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut r = rect(0, 0, 0, 0);
    GetClientRect(hwnd, &mut r);
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, width(&r).max(1), height(&r).max(1));
    let old = SelectObject(mem, bmp as _);
    f(mem, &r);
    BitBlt(dc, 0, 0, width(&r), height(&r), mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp as _);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe fn paint_pane(hwnd: HWND) {
    let p = pal();
    let (decos, scroll) = PANES.with_borrow(|m| m.get(&(hwnd as isize)).map_or((Vec::new(), 0), |p| (p.decos.clone(), p.scroll)));
    buffered(hwnd, |dc, all| {
        draw::fill(dc, all, p.bg);
        let g = Canvas::new(dc);
        let at = |r: &RECT| rect(r.left, r.top - scroll, width(r), height(r));
        for d in &decos {
            match d {
                Deco::Card(r) => { g.round(&at(r), dp(12), p.card); g.outline(&at(r), dp(12), p.line, 1.0, false); }
                Deco::Line(r) => draw::fill(dc, &at(r), p.line),
                Deco::Panel(r) => draw::fill(dc, &at(r), p.card),
                Deco::Logo(r) => logo(&g, &at(r)),
                Deco::Dot(r, t) => g.dot(&at(r), p.tone(*t)),
                Deco::Meter(r, pct) => {
                    let r = at(r);
                    g.round(&r, dp(4), p.line);
                    let w = width(&r) * *pct as i32 / 100;
                    if w > 0 { g.round(&rect(r.left, r.top, w.max(height(&r)), height(&r)), dp(4), p.accent); }
                }
                Deco::Glyph(r, c, t) => draw::text(dc, &c.to_string(), &at(r), font(Font::Glyph), p.tone(*t), DT_CENTER | DT_VCENTER | DT_SINGLELINE),
                Deco::Tile(r, c) => {
                    g.gradient(&at(r), dp(12), p.brand1, p.brand2);
                    draw::text(dc, &c.to_string(), &at(r), font(Font::BigGlyph), p.on_brand, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                Deco::Notice(r, bad) => {
                    let c = if *bad { p.bad } else { p.warn };
                    g.round(&at(r), dp(10), p.card);
                    g.outline(&at(r), dp(10), c, 1.0, false);
                }
                Deco::Ring(r, pct, unknown, turn) => {
                    let (r, w) = (at(r), dp(12) as f32);
                    g.arc(&r, 0.0, 360.0, p.line, w);
                    if *unknown { g.arc(&r, *turn as f32, 100.0, p.accent, w); }
                    else { g.arc(&r, 0.0, *pct as f32 * 3.6, p.accent, w); }
                }
                Deco::Step(r, n, state) => {
                    let r = at(r);
                    if *state == 1 { g.dot(&r, p.accent); } else { g.outline(&r, height(&r), if *state == 0 { p.accent } else { p.line }, 1.5, false); }
                    let (s, f, c) = if *state == 1 { ("\u{E73E}".to_string(), Font::Glyph, p.card) } else { (n.to_string(), Font::Small, p.soft) };
                    if *n > 0 || *state == 1 { draw::text(dc, &s, &r, font(f), c, DT_CENTER | DT_VCENTER | DT_SINGLELINE); }
                }
            }
        }
    });
}

pub fn logo(g: &Canvas, r: &RECT) {
    LOGO.with_borrow_mut(|l| {
        if l.as_ref().is_none_or(|(size, _)| *size != width(r)) {
            *l = draw::Picture::decode(include_bytes!("../../../assets/brand/wsm-256.png"), width(r)).map(|p| (width(r), p));
        }
        if let Some((_, p)) = l { g.picture(p, r); }
    });
}

// ---------- how buttons look ----------
unsafe fn draw_button(n: &NMCUSTOMDRAW) -> LRESULT {
    if n.dwDrawStage != CDDS_PREPAINT { return CDRF_DODEFAULT as LRESULT; }
    let hwnd = n.hdr.hwndFrom;
    let Some(c) = CTLS.with_borrow(|m| m.get(&(hwnd as isize)).cloned()) else { return CDRF_DODEFAULT as LRESULT };
    let p = pal();
    let (r, dc) = (n.rc, n.hdc);
    let state = |bit: u32| n.uItemState & bit != 0;
    let (hot, down, off) = (state(CDIS_HOT), state(CDIS_SELECTED), state(CDIS_DISABLED));
    let back = if c.card { p.card } else { p.bg };
    let label = tr(&c.src);
    let ink = if off { draw::mix(back, p.ink, 45) } else { p.ink };
    const MID: DRAW_TEXT_FORMAT = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
    const LEFT: DRAW_TEXT_FORMAT = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;

    draw::fill(dc, &r, back);
    let g = Canvas::new(dc);
    let mut radius = dp(8);
    match c.kind {
        Kind::Primary => {
            let shade = |c| if off { draw::mix(back, c, 40) } else if down { draw::mix(c, 0, 18) } else if hot { draw::mix(c, 0xff_ffff, 12) } else { c };
            g.gradient(&r, radius, shade(p.brand1), shade(p.brand2));
            draw::text(dc, &label, &r, font(Font::Strong), if off { draw::mix(p.brand1, p.on_brand, 60) } else { p.on_brand }, MID);
        }
        Kind::Push => {
            g.round(&r, radius, if down { p.line } else if hot { p.hover } else { p.control });
            g.outline(&r, radius, if hot && p.contrast { p.accent } else { p.line }, 1.0, false);
            draw::text(dc, &label, &r, font(Font::Strong), ink, MID);
        }
        Kind::Quiet | Kind::Glyph(_) => {
            if hot || down { g.round(&r, radius, if down { p.line } else { p.hover }); }
            match c.kind {
                Kind::Glyph(ch) => draw::text(dc, &ch.to_string(), &r, font(Font::Glyph), ink, MID),
                _ => draw::text(dc, &label, &r, font(Font::Strong), if off { ink } else if hot { p.ink } else { p.soft }, MID),
            }
        }
        Kind::Link => {
            draw::text(dc, &label, &rect(r.left + dp(2), r.top, width(&r), height(&r)), font(Font::Body), p.accent, LEFT);
            let w = draw::measure(&label, font(Font::Body), 0).0;
            if hot { draw::fill(dc, &rect(r.left + dp(2), r.bottom - dp(3), w, 1), p.accent); }
        }
        Kind::Nav(ch) => {
            let on = is_checked(hwnd);
            if on || hot { g.round(&r, radius, if on { p.accent_soft } else { p.hover }); }
            if on { g.round(&rect(r.left, r.top + dp(9), dp(3), height(&r) - dp(18)), dp(2), p.accent); }
            draw::text(dc, &ch.to_string(), &rect(r.left + dp(12), r.top, dp(20), height(&r)), font(Font::Glyph), if on { p.accent } else { p.soft }, MID);
            draw::text(dc, &label, &RECT { left: r.left + dp(44), ..r }, font(Font::Strong), if on { p.ink } else { p.soft }, LEFT);
        }
        Kind::Switch => {
            let on = is_checked(hwnd);
            let t = center(&r, dp(42), dp(22));
            radius = dp(11);
            if on { g.round(&t, radius, if off { draw::mix(back, p.accent, 50) } else { p.accent }); }
            else { g.round(&t, radius, if hot { p.hover } else { p.control }); g.outline(&t, radius, p.soft, 1.0, false); }
            let k = dp(14);
            let x = if on { t.right - k - dp(4) } else { t.left + dp(4) };
            g.dot(&rect(x, t.top + (height(&t) - k) / 2, k, k), if on { back } else { p.soft });
        }
        Kind::Check => {
            let b = rect(r.left + dp(4), r.top + (height(&r) - dp(18)) / 2, dp(18), dp(18));
            if is_checked(hwnd) {
                g.round(&b, dp(4), p.accent);
                draw::text(dc, "\u{E73E}", &b, font(Font::Glyph), back, MID);
            } else {
                g.outline(&b, dp(4), if hot { p.accent } else { p.soft }, 1.0, false);
            }
            draw::text(dc, &label, &RECT { left: b.right + dp(8), ..r }, font(Font::Body), ink, LEFT);
        }
        Kind::Choice => {
            let on = is_checked(hwnd);
            radius = dp(12);
            g.round(&r, radius, if hot && !off { p.hover } else { p.card });
            g.outline(&r, radius, if on { p.accent } else { p.line }, if on { 2.0 } else { 1.0 }, false);
            let b = rect(r.left + dp(18), r.top + dp(20), dp(18), dp(18));
            g.outline(&b, dp(9), if on { p.accent } else { p.faint }, 1.5, false);
            if on { g.dot(&inset(&b, dp(5)), p.accent); }
            let parts: Vec<String> = c.src.split(i18n::SEP).map(tr).collect();
            let x = b.right + dp(14);
            let w = draw::measure(&parts[0], font(Font::Strong), 0).0;
            draw::text(dc, &parts[0], &rect(x, r.top + dp(18), w, dp(22)), font(Font::Strong), ink, LEFT);
            draw::text(dc, &parts[1], &rect(x + w + dp(10), r.top + dp(18), dp(200), dp(22)), font(Font::Small), p.accent, LEFT);
            draw::text(dc, &parts[2], &RECT { left: x, top: r.top + dp(42), right: r.right - dp(18), bottom: r.bottom }, font(Font::Body),
                       if off { ink } else { p.soft }, DT_WORDBREAK);
        }
        _ => {}
    }
    if state(CDIS_FOCUS) && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0 {
        g.outline(&r, radius, p.ink, 2.0, false);
    }
    CDRF_SKIPDEFAULT as LRESULT
}

// ---------- short messages ----------
pub const TOAST_TIMER: usize = 1;
thread_local!(static TOAST: Cell<(HWND, Tone)> = const { Cell::new((null_mut(), Tone::Ink)) });

pub fn toast(text: &str, tone: Tone) {
    let text = tr(text);
    unsafe {
        let mut hwnd = TOAST.get().0;
        if hwnd.is_null() {
            hwnd = CreateWindowExW(0, wide("WsmToast").as_ptr(), null(), WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 0, 0, MAIN.get(), null_mut(),
                                   GetModuleHandleW(null()), null());
        }
        TOAST.set((hwnd, tone));
        SetWindowTextW(hwnd, wide(&text).as_ptr());
        place_toast(true);
        // Screen readers read an alert out by its window text.
        windows_sys::Win32::UI::Accessibility::NotifyWinEvent(EVENT_SYSTEM_ALERT, hwnd, OBJID_ALERT, CHILDID_SELF as i32);
    }
    after(TOAST_TIMER, if tone == Tone::Bad { 7000 } else { 4200 }, || unsafe { ShowWindow(TOAST.get().0, SW_HIDE); });
}

pub fn place_toast(show: bool) {
    let hwnd = TOAST.get().0;
    unsafe {
        if hwnd.is_null() || !(show || IsWindowVisible(hwnd) != 0) { return; }
        let mut c = rect(0, 0, 0, 0);
        GetClientRect(MAIN.get(), &mut c);
        let max = (width(&c) - dp(120)).min(dp(620));
        let text = toast_text(hwnd);
        let w = draw::measure(&text, font(Font::Strong), 0).0.min(max);
        let th = draw::measure(&text, font(Font::Strong), w).1;
        let (w, hh) = (w + dp(44), th + dp(24));
        SetWindowPos(hwnd, HWND_TOP, (width(&c) - w) / 2, c.bottom - hh - dp(28), w, hh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(hwnd, null(), 0);
    }
}

fn toast_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let p = pal();
            buffered(hwnd, |dc, r| {
                draw::fill(dc, r, p.bg);
                let g = Canvas::new(dc);
                g.round(r, dp(10), p.card);
                g.outline(r, dp(10), match TOAST.get().1 { Tone::Ink => p.accent, t => p.tone(t) }, 1.0, false);
                draw::text(dc, &toast_text(hwnd), &inset(r, dp(12)), font(Font::Strong), p.ink, DT_CENTER | DT_WORDBREAK);
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Has a screen reader read a control's text out, as something that just happened.
pub fn announce(id: Id) {
    let hwnd = h(id);
    if unsafe { IsWindowVisible(hwnd) } != 0 {
        unsafe { windows_sys::Win32::UI::Accessibility::NotifyWinEvent(EVENT_SYSTEM_ALERT, hwnd, OBJID_CLIENT, CHILDID_SELF as i32) };
    }
}

/// set_text for a text that reports something.
pub fn say(id: Id, src: &str) {
    let changed = source(h(id)) != src;
    set_text(id, src);
    if changed && !src.is_empty() { announce(id); }
}

/// A control's English text.
pub fn source(hwnd: HWND) -> String { CTLS.with_borrow(|m| m.get(&(hwnd as isize)).map(|c| c.src.clone())).unwrap_or_default() }

pub fn focus(id: Id) { unsafe { SetFocus(h(id)) }; }

pub fn is_closed_combo(hwnd: HWND) -> bool {
    CTLS.with_borrow(|m| m.get(&(hwnd as isize)).is_some_and(|c| c.kind == Kind::Combo))
        && unsafe { SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) } == 0
}
