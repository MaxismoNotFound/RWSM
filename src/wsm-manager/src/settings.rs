//! Settings: one page at a time, picked on the left. Each row is a title, a note and its controls.
use crate::api::{self, Json};
use crate::draw::rect;
use crate::ui::{self, ask, dp, h, toast, Deco, Font, Kind, Layout, Tone};
use crate::{bridge, go, library, view, Id, View};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETPASSWORDCHAR, EM_SETREADONLY};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PAGES: [(&str, &str, char); 8] = [
    ("General", "How WSM starts and where your Mac apps show up.", '\u{E713}'),
    ("macOS", "Your Mac, its version and its storage.", '\u{E7F4}'),
    ("Mac mode", "Use macOS as a Mac: its whole desktop in one window.", '\u{E737}'),
    ("Performance", "Memory, processor, screen size and graphics for macOS.", '\u{EC4A}'),
    ("Devices & files", "iPhone, iPad, Bluetooth and your Windows files.", '\u{E8EA}'),
    ("Runtime password", "The password Mac apps ask for.", '\u{E8D7}'),
    ("Updates", "Keep WSM up to date.", '\u{E895}'),
    ("Help", "Reports and repairs when something doesn't work.", '\u{E897}'),
];
const MACOS: usize = 1;

/// shortcut: devices past this many aren't listed, raise it if a PC ever has more Apple devices.
const USB_ROWS: usize = 16;

// Timer keys.
const MACOS27: usize = 100;
const BUILD27: usize = 101;
const UPDATE: usize = 102;
const EVERY_MINUTE: usize = 103;

struct Row { title: HWND, notes: Vec<HWND>, lines: Vec<Vec<HWND>>, side: Vec<HWND> }
type Card = Vec<Row>;

#[derive(Default)]
struct State {
    pages: Vec<Vec<Card>>,
    resources: Value,
    display: Value,
    graphics: Value,
    update: Value,
    usb: Vec<Value>,
    switch_to: &'static str,
    switch_error: String,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
    static PAGE: Cell<usize> = const { Cell::new(0) };
    static NAV: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static HEAD: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static BODY: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static DOT: Cell<Tone> = const { Cell::new(Tone::Faint) };
    static METER: Cell<u32> = const { Cell::new(0) };
    static ASKED27: Cell<bool> = const { Cell::new(false) };
    static SHOWN: Cell<bool> = const { Cell::new(false) };   // the password is readable
}
static PASSWORD_BUSY: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R { S.with_borrow_mut(f) }

// ---------- the pages ----------
fn text(id: Id, kind: Kind, s: &str) -> HWND { ui::create(BODY.get(), id, kind, s, true) }
fn title(id: Id, s: &str) -> HWND { text(id, Kind::Text(Font::Strong, Tone::Ink), s) }
fn note(id: Id, s: &str) -> HWND { text(id, Kind::Text(Font::Small, Tone::Soft), s) }
fn label(id: Id, s: &str) -> HWND { text(id, Kind::Text(Font::Body, Tone::Ink), s) }
fn push(id: Id, s: &str) -> HWND { text(id, Kind::Push, s) }

/// Fields are evaluated top to bottom, which is the order Tab goes in.
fn row(title_id: Id, name: &str, note_id: Id, about: &str, side: impl FnOnce() -> Vec<HWND>) -> Row {
    Row { title: title(title_id, name), notes: vec![note(note_id, about)], lines: vec![], side: side() }
}

fn hidden(ids: &[Id]) { for id in ids { ui::show(*id, false); } }

pub fn create() {
    let nav = ui::create_pane("Settings sections");
    NAV.set(nav);
    ui::create(nav, Id::SetTitle, Kind::Text(Font::Heading, Tone::Ink), "Settings", false);
    for (i, (name, _, glyph)) in PAGES.iter().enumerate() { ui::create(nav, Id::Nav(i), Kind::Nav(*glyph), name, false); }
    ui::check(Id::Nav(0), true);
    ui::create(nav, Id::About, Kind::Text(Font::Small, Tone::Faint), "WSM", false);

    let head = ui::create_pane("Settings");
    HEAD.set(head);
    ui::create(head, Id::PageTitle, Kind::Text(Font::Heading, Tone::Ink), PAGES[0].0, false);
    ui::create(head, Id::PageSub, Kind::Text(Font::Body, Tone::Soft), PAGES[0].1, false);
    ui::create(head, Id::CloseSettings, Kind::Glyph('\u{E711}'), "Close settings", false);
    ui::set_tip(Id::CloseSettings, "Close settings");

    BODY.set(ui::create_pane("Settings"));
    let switch = |id, name: &'static str| move || vec![text(id, Kind::Switch, name)];
    let button = |id, name: &'static str| move || vec![push(id, name)];

    let general = vec![vec![
        row(Id::AutoStart, "Start with Windows", Id::None, "Start WSM and macOS when you sign in.", switch(Id::AutoStartOn, "Start with Windows")),
        row(Id::MenuFolder, "Start menu folder", Id::None, "Put Mac apps in a \"WSM Apps\" folder. Search finds them either way.",
            switch(Id::MenuFolderOn, "Start menu folder")),
        row(Id::Idle, "Free memory when idle", Id::IdleNote,
            "Shut macOS down 10 minutes after the last Mac app closes, instead of pausing it. The next app takes longer to open.",
            switch(Id::IdleOn, "Free memory when idle")),
        Row {
            notes: vec![note(Id::ScaleNote, "How big Mac apps and their text appear. Auto follows Windows.")],
            title: title(Id::Scale, "Mac app size"), lines: vec![], side: vec![text(Id::ScaleBox, Kind::Combo, "")],
        },
    ]];
    let scales: Vec<_> = [("auto", "Auto"), ("100", "100%"), ("125", "125%"), ("150", "150%"), ("175", "175%"), ("200", "200%"), ("250", "250%")]
        .iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
    ui::set_choices(Id::ScaleBox, &scales, "auto");

    // The first card is the runtime's own (layout_status).
    title(Id::RtVersion, "macOS");
    note(Id::RtState, "—");
    push(Id::RtToggle, "Sleep");
    push(Id::RtStop, "Shut down");
    note(Id::RtMem, "—");
    let macos = vec![vec![
        row(Id::Storage, "Storage", Id::StorageNote, "—", button(Id::FreeSpace, "Free up space")),
        Row {
            title: title(Id::Build27, "macOS 27 · Experimental"),
            notes: vec![note(Id::Build27Note, "—"), note(Id::Build27License, "Uses Liberator, free for noncommercial use.")],
            lines: vec![vec![text(Id::Build27Link, Kind::Link, "Read its license")]],
            side: vec![push(Id::Build27Go, "Build macOS 27")],
        },
        row(Id::Switch, "Go back to macOS 26", Id::SwitchNote, "—", button(Id::SwitchGo, "Go back to 26")),
        row(Id::Apps27, "Apps from macOS 26", Id::Apps27Note, "—", button(Id::Apps27Go, "Bring apps")),
        row(Id::Remove26, "macOS 26", Id::Remove26Note, "—", button(Id::Remove26Go, "Remove macOS 26")),
        row(Id::Repair, "Repair macOS", Id::None, "Installs macOS again. Files in your Windows folders are kept.", button(Id::RepairGo, "Repair")),
    ]];
    hidden(&[Id::Storage, Id::Build27, Id::Switch, Id::Apps27, Id::Remove26]);
    ui::set_tip(Id::FreeSpace, "Gives unused space inside macOS back to Windows. Runs the next time no Mac app is open.");
    ui::set_tip(Id::Build27Go, "Builds macOS 27 next to this macOS 26. Takes hours; macOS restarts a few times.");
    ui::set_tip(Id::Apps27Go, "Copies the apps macOS 27 doesn't have yet from macOS 26, with their settings.");
    ui::set_tip(Id::Remove26Go, "Deletes macOS 26, which macOS 27 was built from. Recovery stays.");

    let mac_mode = vec![
        vec![
            row(Id::Desktop, "Mac mode", Id::None, "Show the whole macOS desktop, with its menu bar, Dock and desktop icons, in one window, instead of giving each Mac app its own Windows window.",
                switch(Id::DesktopOn, "Mac mode")),
            row(Id::OpenDesktop, "Mac desktop", Id::None, "Brings the Mac desktop window back after you close it. Opening a Mac app does too.", button(Id::OpenDesktopGo, "Open")),
        ],
        vec![
            row(Id::None, "Fullscreen", Id::None, "F11 or Alt+Enter switches the Mac desktop between a window and the whole screen.", Vec::new),
            row(Id::None, "Closing the window", Id::None, "Closing it only hides the desktop: your Mac apps keep running, and macOS rests when nothing is open.", Vec::new),
            row(Id::None, "Screen size", Id::None, "Settings > Performance > Mac screen sets the desktop's size. This PC's own screen size fills a monitor without black bars.", Vec::new),
        ],
    ];
    hidden(&[Id::OpenDesktop]);

    let performance = vec![vec![
        Row {
            title: title(Id::Resources, "Memory and processor"),
            notes: vec![note(Id::ResourcesNote, "More memory and cores help large apps such as Xcode.")],
            lines: vec![vec![label(Id::MemoryLabel, "Memory"), text(Id::MemoryBox, Kind::Combo, ""), label(Id::CpuLabel, "CPU cores"), text(Id::CpuBox, Kind::Combo, "")]],
            side: vec![push(Id::ResourcesGo, "Apply")],
        },
        Row {
            title: title(Id::Display, "Mac screen"),
            notes: vec![note(Id::DisplayNote, "The size of macOS' screen. Mac windows can be at most this big.")],
            lines: vec![
                vec![text(Id::DisplayOverride, Kind::Check, "Override native screen size")],
                vec![label(Id::RatioLabel, "Aspect ratio"), text(Id::RatioBox, Kind::Combo, "")],
                vec![label(Id::SizeLabel, "Size"), text(Id::SizeBox, Kind::Combo, "")],
            ],
            side: vec![push(Id::DisplayGo, "Apply")],
        },
        Row {
            title: title(Id::Graphics, "Graphics"),
            notes: vec![note(Id::GraphicsNote, "—"), note(Id::GraphicsHint, "")],
            lines: vec![], side: vec![push(Id::GraphicsGo, "Use compatible graphics")],
        },
    ]];
    hidden(&[Id::Resources, Id::Display, Id::Graphics, Id::RatioLabel, Id::RatioBox, Id::SizeLabel, Id::SizeBox, Id::GraphicsHint]);
    ui::enable(Id::ResourcesGo, false);
    ui::enable(Id::DisplayGo, false);
    let ratios: Vec<_> = DISPLAY_GROUPS.iter().map(|(ratio, label, _)| (ratio.to_string(), label.to_string())).collect();
    ui::set_choices(Id::RatioBox, &ratios, "16:9");

    let mut usb = vec![
        row(Id::Usb, "iPhone, iPad and Bluetooth", Id::UsbNote,
            "An iPhone or iPad connects to macOS by itself, so Finder and Xcode see it. Disconnect gives it back to Windows until you unplug it. A USB Bluetooth adapter (Broadcom) can connect here too.",
            button(Id::UsbRefresh, "Refresh")),
        Row { title: note(Id::UsbState, ""), notes: vec![], lines: vec![], side: vec![] },
    ];
    for i in 0..USB_ROWS {
        usb.push(Row { title: label(Id::UsbName(i), ""), notes: vec![], lines: vec![], side: vec![push(Id::UsbGo(i), "Connect")] });
        ui::show(Id::UsbName(i), false);
    }
    let devices = vec![usb, vec![
        row(Id::Drives, "Windows drives in macOS", Id::None,
            "Your drives are in Finder under Windows, with Desktop, Documents and Downloads in the sidebar. Drag files from File Explorer onto a Mac app to open them.",
            button(Id::OpenShared, "Show in Finder")),
    ]];

    let account = vec![vec![Row {
        notes: vec![note(Id::None, "Type this when a Mac app asks for your password.")],
        title: title(Id::Password, "Runtime password"),   // right before the field, which it names
        lines: vec![
            vec![text(Id::PasswordBox, Kind::Edit, ""), push(Id::PasswordShow, "Show"), push(Id::PasswordChange, "Change")],
            vec![label(Id::NewLabel, "New password")], vec![text(Id::NewBox, Kind::Edit, "")],
            vec![label(Id::ConfirmLabel, "Confirm new password")], vec![text(Id::ConfirmBox, Kind::Edit, "")],
            vec![note(Id::PasswordRules, "8–128 standard printable characters.")],
            vec![text(Id::PasswordSave, Kind::Primary, "Save password")],
            vec![note(Id::PasswordMessage, "")],
        ],
        side: vec![],
    }]];
    unsafe {
        SendMessageW(h(Id::PasswordBox), EM_SETREADONLY, 1, 0);
        SendMessageW(h(Id::PasswordBox), EM_SETPASSWORDCHAR, 0, 0);   // it only ever holds the password while it's shown
        for id in [Id::NewBox, Id::ConfirmBox] { SendMessageW(h(id), EM_LIMITTEXT, 128, 0); }
    }
    show_password_form(false);

    let updates = vec![vec![
        row(Id::Update, "WSM", Id::UpdateNote, "Checks for updates once a day.", button(Id::UpdateGo, "Check now")),
        row(Id::UpdateAuto, "Install updates automatically", Id::None, "Only while macOS is shut down. macOS, your apps and settings stay.",
            switch(Id::UpdateAutoOn, "Install updates automatically")),
    ]];
    let help = vec![vec![
        row(Id::Report, "Diagnostic report", Id::None, "Collects logs, with your user name and file paths removed.", button(Id::ReportGo, "Save")),
    ]];
    with(|s| s.pages = vec![general, macos, mac_mode, performance, devices, account, updates, help]);
    language_changed();
}

/// ui::retranslate leaves what's in the fields alone.
pub fn language_changed() { if !SHOWN.get() { hide_password(); } }

pub fn layout(c: &RECT, on: bool) {
    let (nav_w, head_h) = (dp(264), dp(104));
    ui::place_pane(NAV.get(), on.then_some(rect(0, 0, nav_w, c.bottom)));
    ui::place_pane(HEAD.get(), on.then_some(rect(nav_w, 0, c.right - nav_w, head_h)));
    ui::place_pane(BODY.get(), on.then_some(rect(nav_w, head_h, c.right - nav_w, c.bottom - head_h)));
    if !on { return; }

    let mut l = Layout::new(NAV.get());
    l.deco(Deco::Logo(rect(dp(20), dp(28), dp(36), dp(36))));
    let t = ui::natural_size(h(Id::SetTitle));
    l.put(h(Id::SetTitle), dp(68), dp(46) - t.1 / 2, t.0, t.1);
    for i in 0..PAGES.len() { l.put(h(Id::Nav(i)), dp(12), dp(88) + i as i32 * dp(42), l.w - dp(24), dp(38)); }
    let a = ui::natural_size(h(Id::About));
    l.put(h(Id::About), dp(24), l.h - a.1 - dp(18), a.0, a.1);
    l.finish();

    let mut l = Layout::new(HEAD.get());
    l.deco(Deco::Tile(rect(dp(24), dp(28), dp(48), dp(48)), PAGES[PAGE.get()].2));
    let t = ui::natural_size(h(Id::PageTitle));
    let w = l.w - dp(88) - dp(80);
    l.put(h(Id::PageTitle), dp(88), dp(24), t.0.min(w), t.1);
    l.text(h(Id::PageSub), dp(88), dp(24) + t.1 + dp(2), w);
    l.put(h(Id::CloseSettings), l.w - dp(60), dp(32), dp(36), dp(36));
    l.finish();

    let mut l = Layout::new(BODY.get());
    let (x, w) = (dp(24), (l.w - dp(48) - dp(8)).min(dp(860)));
    l.y = dp(4);
    if PAGE.get() == MACOS { layout_status(&mut l, x, w); }
    let page = with(|s| std::mem::take(&mut s.pages[PAGE.get()]));
    for card in &page { layout_card(&mut l, card, x, w); }
    with(|s| s.pages[PAGE.get()] = page);
    l.y += dp(12);
    l.finish();
}

fn layout_card(l: &mut Layout, card: &Card, x: i32, w: i32) {
    let top = l.y;
    let at = l.decos_len();
    for r in card.iter().filter(|r| ui::is_shown(r.title)) {
        if l.y > top { l.deco(Deco::Line(rect(x + dp(18), l.y, w - dp(36), 1))); }
        let y = l.y + dp(15);
        let sizes: Vec<_> = r.side.iter().filter(|c| ui::is_shown(**c)).map(|c| (*c, ui::natural_size(*c))).collect();
        let side_w: i32 = sizes.iter().map(|(_, s)| s.0 + dp(12)).sum();
        let text_w = w - dp(36) - side_w;
        let side_h = sizes.iter().map(|(_, s)| s.1).max().unwrap_or(0);
        let alone = r.notes.is_empty() && r.lines.is_empty();
        let title_y = if alone { y + (side_h - ui::natural_size(r.title).1).max(0) / 2 } else { y };
        let mut ty = title_y + l.text(r.title, x + dp(18), title_y, text_w);
        for n in r.notes.iter().filter(|n| ui::is_shown(**n)) { ty += dp(3) + l.text(*n, x + dp(18), ty + dp(3), text_w); }
        for line in &r.lines {
            let used = l.row(line, x + dp(18), ty + dp(8), x + w - dp(18) - side_w);
            if used > 0 { ty += dp(8) + used; }
        }
        let bottom = ty.max(y + side_h);
        let mut sx = x + w - dp(18) - side_w + dp(12);
        for (c, (cw, ch)) in sizes {
            l.put(c, sx, y + (bottom - y - ch) / 2, cw, ch);
            sx += cw + dp(12);
        }
        l.y = bottom + dp(15);
    }
    if l.y > top {
        l.deco_at(at, Deco::Card(rect(x, top, w, l.y - top)));   // under its lines
        l.y += dp(14);
    }
}

fn layout_status(l: &mut Layout, x: i32, w: i32) {
    let (top, tx) = (l.y, x + dp(42));
    let buttons = [h(Id::RtToggle), h(Id::RtStop)].map(|b| (b, ui::natural_size(b)));
    let buttons_w: i32 = buttons.iter().map(|(_, s)| s.0 + dp(8)).sum();
    let text_w = w - dp(60) - buttons_w;
    let y = top + dp(16);
    let th = l.text(h(Id::RtVersion), tx, y, text_w);
    let sh = l.text(h(Id::RtState), tx, y + th + dp(3), text_w);
    let mut bx = x + w - dp(18) - buttons_w + dp(8);
    for (b, (bw, bh)) in buttons { l.put(b, bx, y + (th + sh + dp(3) - bh) / 2, bw, bh); bx += bw + dp(8); }
    let my = y + th + sh + dp(17);
    let mh = l.text(h(Id::RtMem), x + dp(18), my, w - dp(36));
    l.y = my + mh + dp(8) + dp(8) + dp(18);
    l.deco(Deco::Card(rect(x, top, w, l.y - top)));
    l.deco(Deco::Dot(rect(x + dp(18), y + (th - dp(11)) / 2 + dp(1), dp(11), dp(11)), DOT.get()));
    l.deco(Deco::Meter(rect(x + dp(18), my + mh + dp(8), w - dp(36), dp(8)), METER.get()));
    l.y += dp(14);
}

fn show_page(page: usize) {
    PAGE.set(page);
    ui::set_text(Id::PageTitle, PAGES[page].0);
    ui::set_text(Id::PageSub, PAGES[page].1);
    ui::scroll_top(BODY.get());
    ui::ask_layout();
}

// ---------- opening, closing, clicks ----------
pub fn opened() {
    refresh_switch(Id::AutoStartOn);
    refresh_usb();
    refresh_resources(true);
    refresh_graphics();
    refresh_update();
    for id in [Id::IdleOn, Id::DesktopOn, Id::MenuFolderOn] { refresh_switch(id); }
    refresh_scale();
}

pub fn closed() {
    hide_password();
    set_field(Id::NewBox, "");
    set_field(Id::ConfirmBox, "");
    show_password_form(false);
    ui::set_text(Id::PasswordMessage, "");
}

pub fn on_click(id: Id) {
    match id {
        Id::Nav(page) => show_page(page),
        Id::CloseSettings => go(View::Library),
        Id::AutoStartOn | Id::MenuFolderOn | Id::IdleOn | Id::DesktopOn | Id::UpdateAutoOn => flip(id),
        Id::RtToggle => {
            let path = if library::awake() { "/api/vm/sleep" } else { "/api/vm/start" };
            ui::task(move || api::post(path, ""), |_| library::refresh_runtime());
        }
        Id::RtStop => {
            if !ask("Shut down macOS? Open Mac apps will close.") { return; }
            ui::task(|| api::post("/api/vm/stop", ""), |r| {
                if !r.ok() { toast(&r.error_or("Couldn't shut down the runtime."), Tone::Bad); }
                library::refresh_runtime();
            });
        }
        Id::FreeSpace => ui::task(|| api::post("/api/vm/compact", ""), |r| {
            if r.ok() { toast("WSM will free up space the next time no Mac app is open for a few minutes.", Tone::Ok) }
            else { toast("Couldn't schedule that. Try again.", Tone::Bad) }
        }),
        Id::RepairGo => go(View::Setup),
        Id::OpenDesktopGo => simple(id, "/api/desktop/open", "Couldn't open the macOS desktop."),
        Id::OpenShared => ui::task(|| api::post("/api/fs/open", ""), |r| if r.as_ref().is_none_or(|v| v["ok"] == Value::Bool(false)) {
            toast(&r.error_or("Couldn't open Finder."), Tone::Bad);
        }),
        Id::ResourcesGo => apply_resources(),
        Id::DisplayOverride => { show_sizes(ui::checked(id)); display_changed(); }
        Id::DisplayGo => apply_display(),
        Id::GraphicsGo => switch_graphics(),
        Id::UsbRefresh => refresh_usb(),
        Id::UsbGo(i) => connect_usb(i),
        Id::PasswordShow => if SHOWN.get() { hide_password() } else { read_password() },
        Id::PasswordChange => show_password_form(!ui::shown(Id::NewBox)),
        Id::PasswordSave => change_password(),
        Id::UpdateGo => update(),
        Id::ReportGo => ui::task(|| api::post("/api/diagnostics/export", ""), |r| {
            if r.ok() { toast(&format!("Report saved to {}", r.s("path")), Tone::Ok) } else { toast("Couldn't save the report.", Tone::Bad) }
        }),
        Id::Build27Go => build_27(),
        Id::Build27Link => ui::task(|| api::post("/api/macos27/license", ""), |_| {}),
        Id::SwitchGo => switch_macos(),
        Id::Apps27Go => begin_27("/api/macos27/apps", String::new(), "Bringing your apps from macOS 26…", "Couldn't start copying the apps."),
        Id::Remove26Go => remove_26(),
        _ => {}
    }
}

pub fn on_change(id: Id) {
    match id {
        Id::ScaleBox => set_scale(),
        Id::MemoryBox | Id::CpuBox => {
            let same = with(|s| ui::chosen(Id::MemoryBox) == s.resources["memory_mib"].to_string() && ui::chosen(Id::CpuBox) == s.resources["cpus"].to_string());
            ui::enable(Id::ResourcesGo, !same);
        }
        Id::RatioBox => { fill_sizes(&ui::chosen(Id::SizeBox)); display_changed(); }
        Id::SizeBox => display_changed(),
        _ => {}
    }
}

/// A button that only asks for something, and says so when it fails.
fn simple(id: Id, path: &'static str, failed: &'static str) {
    ui::enable(id, false);
    ui::task(move || api::post(path, ""), move |r| {
        if !r.ok() { toast(&r.error_or(failed), Tone::Bad); }
        ui::enable(id, true);
    });
}

// ---------- switches ----------
struct Setting { path: &'static str, failed: &'static str, on: &'static str, off: &'static str }

fn setting(id: Id) -> Setting {
    let s = |path, failed, on, off| Setting { path, failed, on, off };
    const FAILED: &str = "Couldn't change the setting.";
    match id {
        Id::AutoStartOn => s("/api/settings/auto-start", "Couldn't change startup settings.", "", ""),
        Id::MenuFolderOn => s("/api/settings/start-menu-folder", FAILED, "Mac apps are moving to the WSM Apps folder.", "Mac apps are moving back next to Windows apps."),
        Id::DesktopOn => s("/api/settings/desktop-mode", FAILED, "macOS now opens as one desktop window.", "Mac apps open in their own windows again."),
        Id::UpdateAutoOn => s("/api/update/auto", "Couldn't change the update setting.", "", ""),
        _ => s("/api/settings/idle-shutdown", FAILED, "", ""),
    }
}

/// The switch itself moves when the service confirms it.
fn flip(id: Id) {
    let (on, s) = (!ui::checked(id), setting(id));
    ui::task(move || api::post(s.path, if on { "on" } else { "off" }), move |r| {
        if !r.ok() { toast(s.failed, Tone::Bad); }
        else if !s.on.is_empty() { toast(if on { s.on } else { s.off }, Tone::Ink); }
        if id == Id::UpdateAutoOn { refresh_update(); } else { refresh_switch(id); }
    });
}

fn refresh_switch(id: Id) {
    ui::task(move || api::get(setting(id).path), move |r| {
        if r.is_none() {
            if id == Id::AutoStartOn { toast("Couldn't read startup settings.", Tone::Bad); }
            return;
        }
        let on = r.b("enabled");
        ui::check(id, on);
        if id == Id::DesktopOn { ui::show(Id::OpenDesktop, on); }
        if id == Id::IdleOn && !on && r.n("host_mib") > 0.0 && r.n("host_mib") <= 8192.0 {
            ui::set_text(Id::IdleNote, "Recommended on this PC: shut macOS down 10 minutes after the last Mac app closes, instead of pausing it. Gives its memory back to Windows; the next app takes longer to open.");
        }
    });
}

fn refresh_scale() {
    ui::task(|| api::get("/api/settings/ui-scale"), |r| {
        if r.is_none() { return; }
        ui::choose(Id::ScaleBox, r.s("setting"));
        let end = if r.s("setting") == "auto" { format!(" ({}% on this PC).", r.n("scale")) } else { ".".into() };
        ui::set_text(Id::ScaleNote, &format!("How big Mac apps and their text appear. Auto matches Windows' display scaling{end}"));
    });
}

fn set_scale() {
    let want = ui::chosen(Id::ScaleBox);
    ui::enable(Id::ScaleBox, false);
    ui::task(move || api::post("/api/settings/ui-scale", &want), |r| {
        if !r.ok() { toast("Couldn't change the size.", Tone::Bad); }
        ui::enable(Id::ScaleBox, true);
        refresh_scale();
    });
}

// ---------- memory and CPU cores ----------
/// The usual choices this PC can have, and the current one.
fn choices(usual: &[i64], least: i64, most: i64, now: i64) -> Vec<i64> {
    let mut all: Vec<i64> = usual.iter().copied().chain([now]).filter(|v| *v >= least && (*v <= most || *v == now)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn memory_label(mib: i64) -> String {
    let gb = if mib % 1024 == 0 { (mib / 1024).to_string() } else { format!("{:.1}", mib as f64 / 1024.0) };
    format!("{gb} GB{}", if mib == 5120 { " (default)" } else { "" })
}

fn refresh_resources(then_display: bool) {
    ui::task(|| api::get("/api/settings/resources"), move |r| {
        let Some(r) = r else { return if then_display { refresh_display() } };
        let (mem, cpus) = (r.n("memory_mib") as i64, r.n("cpus") as i64);
        if cpus == 0 { ui::show(Id::Resources, false); return if then_display { refresh_display() } }
        let memory = choices(&[4096, 5120, 6144, 8192, 10240, 12288, 16384, 20480, 24576, 32768, 49152, 65536], 4096, r.n("max_mib") as i64, mem);
        let memory: Vec<_> = memory.into_iter().map(|m| (m.to_string(), memory_label(m))).collect();
        ui::set_choices(Id::MemoryBox, &memory, &mem.to_string());
        let cores: Vec<_> = choices(&[2, 4, 6, 8, 10, 12, 14, 16], 2, r.n("max_cpus") as i64, cpus).into_iter()
            .map(|c| (c.to_string(), format!("{c}{}", if c == 4 { " (default)" } else { "" }))).collect();
        ui::set_choices(Id::CpuBox, &cores, &cpus.to_string());
        ui::enable(Id::ResourcesGo, false);
        ui::set_text(Id::ResourcesNote, &format!("This PC has {:.0} GB of memory and {} logical cores. More memory and cores help large apps such as Xcode; macOS uses them only while it runs.",
                                                 r.n("host_mib") / 1024.0, r.n("host_cpus")));
        ui::show(Id::Resources, true);
        with(|s| s.resources = r);
        if then_display { refresh_display(); }
    });
}

fn apply_resources() {
    ui::enable(Id::ResourcesGo, false);
    let want = format!("{} {}", ui::chosen(Id::CpuBox), ui::chosen(Id::MemoryBox));
    ui::task(move || api::post("/api/settings/resources", &want), |r| {
        refresh_resources(false);
        saved(r, "Couldn't change the runtime's resources.", "resources");
    });
}

/// After a change that macOS only takes over when it starts.
fn saved(r: Option<Value>, failed: &str, what: &'static str) {
    if !r.ok() { toast(&r.error_or(failed), Tone::Bad); return; }
    if !r.b("restart_needed") { toast("Saved.", Tone::Ink); return; }
    if ask(&format!("Restart macOS now to use the new {what}? Open Mac apps will close.")) {
        ui::task(|| if api::post("/api/vm/stop", "").ok() { api::post("/api/vm/start", ""); }, move |_| {
            library::refresh_runtime();
            toast(&format!("macOS is restarting with the new {what}."), Tone::Ink);
        });
    } else {
        toast(&format!("Saved. The new {what} {} the next time macOS starts.", if what.ends_with('s') { "apply" } else { "applies" }), Tone::Ink);
    }
}

// ---------- the Mac's screen size (#165) ----------
const DISPLAY_GROUPS: [(&str, &str, &[(&str, &str)]); 4] = [
    ("16:9", "16:9", &[("1280x720", "1280 × 720"), ("1600x900", "1600 × 900"), ("1920x1080", "1920 × 1080"), ("2560x1440", "2560 × 1440"),
                       ("3200x1800", "3200 × 1800"), ("3840x2160", "3840 × 2160 — sharp (Retina)")]),
    ("16:10", "16:10", &[("1280x800", "1280 × 800"), ("1440x900", "1440 × 900"), ("1680x1050", "1680 × 1050"), ("1920x1200", "1920 × 1200"),
                         ("2560x1600", "2560 × 1600"), ("2880x1800", "2880 × 1800"), ("3840x2400", "3840 × 2400 — sharp (Retina)")]),
    ("21:9", "21:9 (ultrawide)", &[("2560x1080", "2560 × 1080"), ("3440x1440", "3440 × 1440"), ("3840x1600", "3840 × 1600")]),
    ("32:9", "32:9 (super ultrawide)", &[("3840x1080", "3840 × 1080"), ("5120x1440", "5120 × 1440")]),
];

fn ratio_of(size: &str) -> Option<&'static str> {
    DISPLAY_GROUPS.iter().find(|g| g.2.iter().any(|s| s.0 == size)).map(|g| g.0)
}

fn fill_sizes(preferred: &str) {
    let ratio = ui::chosen(Id::RatioBox);
    let sizes = DISPLAY_GROUPS.iter().find(|g| g.0 == ratio).unwrap_or(&DISPLAY_GROUPS[0]).2;
    let pick = if sizes.iter().any(|s| s.0 == preferred) { preferred } else { sizes[0].0 };
    ui::set_choices(Id::SizeBox, &sizes.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect::<Vec<_>>(), pick);
}

fn show_sizes(on: bool) { for id in [Id::RatioLabel, Id::RatioBox, Id::SizeLabel, Id::SizeBox] { ui::show(id, on); } }

fn display_changed() {
    let native = !ui::checked(Id::DisplayOverride);
    let (was_native, resolution) = with(|s| (s.display.b("native_mode"), s.display.s("resolution").to_string()));
    ui::enable(Id::DisplayGo, native != was_native || (!native && ui::chosen(Id::SizeBox) != resolution));
}

fn refresh_display() {
    ui::task(|| api::get("/api/settings/display"), |d| {
        let Some(d) = d else { return };
        if d.s("resolution").is_empty() || with(|s| s.resources.is_null()) { ui::show(Id::Display, false); return; }
        let native = d.b("native_mode");
        ui::check(Id::DisplayOverride, !native);
        let current = if native && d.n("host_width") > 0.0 { format!("{}x{}", d.n("host_width"), d.n("host_height")) } else { d.s("resolution").to_string() };
        ui::choose(Id::RatioBox, ratio_of(&current).or_else(|| ratio_of(d.s("resolution"))).unwrap_or("16:9"));
        fill_sizes(&current);
        show_sizes(!native);
        ui::enable(Id::DisplayGo, false);
        ui::set_text(Id::DisplayNote, "Native follows this PC's current screen size. Turn on the override to choose a fixed Mac screen size. Larger sizes use more of the GPU and CPU while apps are open.");
        ui::show(Id::Display, true);
        with(|s| s.display = d);
    });
}

fn apply_display() {
    ui::enable(Id::DisplayGo, false);
    let want = if ui::checked(Id::DisplayOverride) { ui::chosen(Id::SizeBox) } else { "native".into() };
    ui::task(move || api::post("/api/settings/display", &want), |r| {
        refresh_display();
        saved(r, "Couldn't change the Mac screen size.", "screen size");
    });
}

// ---------- graphics ----------
fn graphics_note(g: &Value) -> String {
    let (lost, on27) = (g.n("gpu_lost"), g.b("macos27"));
    if g.s("mode") == "reims-vgpu" {
        let gpu = if g.s("gpu").is_empty() { String::new() } else { format!(" on {}", g.s("gpu")) };
        let mut note = format!("GPU acceleration{gpu}.");
        note += if on27 { " macOS 27 needs it." } else { " If Mac windows stay black, compatible graphics draw them without the GPU (slower, no 3D)." };
        if lost > 0.0 {
            note += " The GPU stopped drawing today and WSM restarted macOS";
            note += if on27 || lost > 1.0 { "." } else { "; if it happens again, WSM switches to compatible graphics." };
        }
        return note;
    }
    let why = match g["fallback"].s("reason") {
        "device-lost" => " WSM switched to them because the GPU stopped drawing twice.",
        "below-floor" => " WSM switched to them because this GPU lacks Vulkan features WSM's GPU acceleration needs.",
        _ => "",
    };
    format!("Compatible graphics: every app shows, but without GPU acceleration (slower, no 3D or WebGL).{why}")
}

fn refresh_graphics() {
    ui::task(|| api::get("/api/settings/graphics"), |g| {
        let Some(g) = g else { return };
        if !g.b("installed") { ui::show(Id::Graphics, false); return; }
        let accelerated = g.s("mode") == "reims-vgpu";
        ui::set_text(Id::GraphicsNote, &graphics_note(&g));
        ui::set_text(Id::GraphicsGo, if accelerated { "Use compatible graphics" } else { "Use GPU acceleration" });
        ui::show(Id::GraphicsGo, !(accelerated && g.b("macos27")));
        ui::set_text(Id::GraphicsHint, g.s("hint"));
        ui::show(Id::GraphicsHint, !g.s("hint").is_empty() && (!accelerated || g.n("gpu_lost") > 0.0));
        ui::enable(Id::GraphicsGo, true);
        ui::show(Id::Graphics, true);
        with(|s| s.graphics = g);
    });
}

fn switch_graphics() {
    let compatible = with(|s| s.graphics.s("mode") == "reims-vgpu");
    if !ask(if compatible { "Switch to compatible graphics?\n\nmacOS restarts and open Mac apps close. Apps draw without the GPU: slower, and 3D, maps and WebGL may not show." }
            else { "Turn GPU acceleration back on?\n\nmacOS restarts and open Mac apps close." }) { return; }
    ui::enable(Id::GraphicsGo, false);
    let body = json!({ "mode": if compatible { "vmware-svga" } else { "reims-vgpu" } }).to_string();
    ui::task(move || api::post("/api/settings/graphics", &body), move |r| {
        if !r.ok() { toast(&r.error_or("Couldn't change the graphics."), Tone::Bad); }
        else { toast(if compatible { "Compatible graphics are on." } else { "GPU acceleration is on." }, Tone::Ink); }
        ui::enable(Id::GraphicsGo, true);
        refresh_graphics();
        library::refresh_runtime();
    });
}

// ---------- USB ----------
fn usb_name(d: &Value) -> String {
    let hex = |key: &str| format!("{:04x}", d[key].as_u64().unwrap_or(0x05ac));
    let kind = if d.s("kind") == "bluetooth" { "Bluetooth adapter" } else if d.b("auto") { "iPhone or iPad" } else { "Apple device" };
    format!("{kind} · {}:{}{}", hex("vendor"), hex("product"), if d.b("attached") { " · in macOS" } else { "" })
}

fn refresh_usb() {
    let say = |text: &str| {
        ui::say(Id::UsbState, text);
        ui::show(Id::UsbState, !text.is_empty());
    };
    say("Looking for Apple USB devices…");
    ui::task(|| api::get("/api/usb/devices"), move |r| {
        let devices = r.as_ref().and_then(|v| v["devices"].as_array().cloned()).unwrap_or_default();
        if r.is_none() { say("Couldn't list USB devices."); }
        else if !r.ok() { say(&r.error_or("USB support is unavailable.")); }
        else { say(if devices.is_empty() { "No iPhone, iPad or USB Bluetooth adapter found." } else { "" }); }
        for i in 0..USB_ROWS {
            let d = devices.get(i).filter(|_| r.ok());
            ui::show(Id::UsbName(i), d.is_some());
            if let Some(d) = d {
                ui::set_text(Id::UsbName(i), &usb_name(d));
                ui::set_text(Id::UsbGo(i), if d.b("attached") { "Disconnect" } else { "Connect" });
                ui::enable(Id::UsbGo(i), true);
            }
        }
        with(|s| s.usb = devices);
    });
}

fn connect_usb(i: usize) {
    let Some(d) = with(|s| s.usb.get(i).cloned()) else { return };
    ui::enable(Id::UsbGo(i), false);
    let path = if d.b("attached") { "/api/usb/detach" } else { "/api/usb/attach" };
    let body = format!("{} {} {} {}", d["bus"], d["address"], d["product"], d["vendor"].as_u64().unwrap_or(1452));
    ui::task(move || api::post(path, &body), |r| {
        if !r.ok() { toast(&r.error_or("Couldn't change USB connection."), Tone::Bad); }
        refresh_usb();
    });
}

// ---------- the runtime password ----------
// Read and changed here, never over the HTTP API.
fn set_field(id: Id, value: &str) { unsafe { SetWindowTextW(h(id), ui::wide(value).as_ptr()) }; }

fn show_password_form(on: bool) {
    for id in [Id::NewLabel, Id::NewBox, Id::ConfirmLabel, Id::ConfirmBox, Id::PasswordRules, Id::PasswordSave] { ui::show(id, on); }
}

fn hide_password() {
    SHOWN.set(false);
    set_field(Id::PasswordBox, &crate::i18n::tr("Hidden"));
    ui::set_text(Id::PasswordShow, "Show");
}

fn read_password() {
    let pending = bridge::password_pending();
    let busy = if pending { PASSWORD_BUSY.swap(true, Ordering::SeqCst) } else { PASSWORD_BUSY.load(Ordering::SeqCst) };
    if busy { ui::say(Id::PasswordMessage, "A password change is in progress."); return; }
    ui::task(move || {
        if !pending { return bridge::password_read(); }
        // An earlier change was interrupted: ask macOS which password it took.
        api::post("/api/vm/start", "");
        let r = bridge::password_reconcile().and_then(|_| bridge::password_read());
        PASSWORD_BUSY.store(false, Ordering::SeqCst);
        r
    }, |r| {
        if view() != View::Settings { return; }
        match r {
            Ok(password) => {
                SHOWN.set(true);
                set_field(Id::PasswordBox, &password);
                ui::set_text(Id::PasswordShow, "Hide");
                ui::set_text(Id::PasswordMessage, "");
            }
            Err(e) => ui::say(Id::PasswordMessage, if e.is_empty() { "Password is unavailable." } else { &e }),
        }
    });
}

fn password_problem(new: &str, again: &str) -> Option<&'static str> {
    if new != again { return Some("Passwords do not match."); }
    let fits = (8..=128).contains(&new.len()) && new.bytes().all(|b| (0x20..=0x7e).contains(&b));
    (!fits).then_some("Use 8–128 standard printable characters.")
}

fn change_password() {
    let new = ui::window_text(Id::NewBox);
    if let Some(problem) = password_problem(&new, &ui::window_text(Id::ConfirmBox)) { ui::say(Id::PasswordMessage, problem); return; }
    if PASSWORD_BUSY.swap(true, Ordering::SeqCst) { ui::say(Id::PasswordMessage, "A password change is already in progress."); return; }
    ui::enable(Id::PasswordSave, false);
    ui::say(Id::PasswordMessage, "Changing password…");
    ui::task(move || {
        api::post("/api/vm/start", "");   // the change needs macOS running
        let r = bridge::password_change(&new);
        PASSWORD_BUSY.store(false, Ordering::SeqCst);
        r
    }, |r| {
        ui::enable(Id::PasswordSave, true);
        match r {
            Ok(_) => {
                ui::say(Id::PasswordMessage, "Password updated.");
                set_field(Id::NewBox, "");
                set_field(Id::ConfirmBox, "");
                show_password_form(false);
                hide_password();
            }
            Err(e) => ui::say(Id::PasswordMessage, if e.is_empty() { "Password could not be changed." } else { &e }),
        }
    });
}

// ---------- updates ----------
fn local_time(unix: i64) -> String {
    use windows_sys::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = ((unix + 11_644_473_600) * 10_000_000) as u64;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut date, mut time) = ([0u16; 80], [0u16; 80]);
    unsafe {
        let (mut utc, mut local) = (std::mem::zeroed(), std::mem::zeroed());
        FileTimeToSystemTime(&file, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        GetDateFormatEx(std::ptr::null(), DATE_SHORTDATE, &local, std::ptr::null(), date.as_mut_ptr(), 80, std::ptr::null());
        GetTimeFormatEx(std::ptr::null(), 0, &local, std::ptr::null(), time.as_mut_ptr(), 80);
    }
    let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(0)]);
    format!("{} {}", s(&date), s(&time))
}

fn refresh_update() {
    ui::task(|| api::get("/api/update/status"), |u| {
        let Some(u) = u else { return };
        let (current, latest) = (u.s("current"), u.s("latest"));
        ui::set_text(Id::Update, format!("WSM {current}").trim());
        if !current.is_empty() { ui::set_text(Id::About, &format!("WSM {current}")); }
        ui::check(Id::UpdateAutoOn, u.b("automatic"));
        ui::enable(Id::UpdateGo, !(u.b("checking") || u.b("installing")));
        let (note, action) = if u.b("installing") { (format!("Installing WSM {latest}… WSM closes and opens again."), "Updating".into()) }
            else if u.b("checking") { ("Checking for updates…".into(), "Checking".into()) }
            else if u.b("available") { (format!("WSM {latest} is available.{}", if u.b("winget") { " It installs through winget." } else { "" }), format!("Update to {latest}")) }
            else if !u.s("error").is_empty() { (u.s("error").into(), "Check now".into()) }
            else if u.n("checked_at") > 0.0 { (format!("Up to date. Last checked {}.", local_time(u.n("checked_at") as i64)), "Check now".into()) }
            else { ("Checks for updates once a day.".into(), "Check now".to_string()) };
        ui::say(Id::UpdateNote, &note);
        ui::set_text(Id::UpdateGo, &action);
        if u.b("checking") && view() == View::Settings { ui::after(UPDATE, 1500, refresh_update); } else { ui::cancel(UPDATE); }
        with(|s| s.update = u);
    });
}

fn update() {
    let (available, latest) = with(|s| (s.update.b("available"), s.update.s("latest").to_string()));
    if !available { ui::task(|| api::post("/api/update/check", ""), |_| refresh_update()); return; }
    if !ask(&format!("Install WSM {latest} now? macOS shuts down and WSM closes during the update. Save your work in Mac apps first.")) { return; }
    ui::enable(Id::UpdateGo, false);
    ui::task(|| api::post("/api/update/install", ""), |r| {
        if !r.ok() { toast(&r.error_or("The update couldn't be started."), Tone::Bad); }
        else { toast("Installing the update. WSM opens again when it's done.", Tone::Ink); }
        refresh_update();
    });
}

// ---------- what the library already knows ----------
pub fn show_runtime(tone: Tone, text: &str, awake: bool) {
    if DOT.replace(tone) != tone { ui::ask_layout(); }
    ui::set_text(Id::RtState, text);
    ui::set_text(Id::RtToggle, if awake { "Sleep" } else { "Wake" });
}

pub fn show_memory(used: f64, ram: f64) {
    if ram <= 0.0 { return; }
    ui::set_text(Id::RtMem, &if used > 0.0 { format!("{:.1} GB in use of {:.0} GB", used / 1024.0, ram / 1024.0) }
                 else { format!("Up to {:.0} GB while Mac apps are open", ram / 1024.0) });
    let percent = (used / ram * 100.0).min(100.0) as u32;
    if METER.replace(percent) != percent { ui::ask_layout(); }
}

pub fn show_storage(drive: &str, bus: &str, slow: bool) {
    let kind = match bus { "nvme" => " (NVMe SSD)", "usb" => " (USB drive)", _ => "" };
    ui::set_text(Id::StorageNote, &if slow { format!("The runtime is on a hard disk ({drive}). Mac apps start much faster from an SSD.") }
                 else { format!("The runtime is on {drive}{kind}.") });
    ui::show(Id::Storage, true);
}

pub fn start_runtime() { ui::task(|| api::post("/api/vm/start", ""), |_| library::refresh_runtime()); }

// ---------- macOS 27 ----------
// macOS 27 is built from the macOS 26 it was installed over, which stays on the disk.

pub fn start() {
    fn every_minute() {
        ui::after(EVERY_MINUTE, 60_000, || {
            if view() == View::Setup { return; }
            check_build();
            if ui::shown(Id::Remove26) || !ASKED27.get() { check_27(); }
            every_minute();
        });
    }
    ASKED27.set(false);
    ui::after(MACOS27, 3000, check_27);
    ui::after(BUILD27, 4000, check_build);
    every_minute();
}

fn gb(mb: f64) -> String { format!("{:.0} GB", mb / 1024.0) }

/// Whether macOS 26 can be deleted. WSM asks macOS once (a dry run) and keeps the answer.
fn check_27() {
    if view() == View::Setup { return; }
    ui::task(|| api::get("/api/macos27/status"), |s| {
        let Some(s) = s else { return };
        let last = &s["last"];
        if !last.s("version").is_empty() {
            // "macOS Tahoe 26.7"; macOS 27 has no name in its own files yet, so its number alone.
            let name = if last.s("version").starts_with("26.") { "macOS Tahoe" } else { "macOS" };
            ui::set_text(Id::RtVersion, &format!("{name} {}", last.s("version")));
        }
        if s.b("busy") {
            let removing = s.s("phase") == "removing";
            ui::show(Id::Remove26, removing || last.b("macos27"));
            if removing { ui::set_text(Id::Remove26Note, "Removing macOS 26… This takes a few minutes."); ui::enable(Id::Remove26Go, false); }
            ui::after(MACOS27, 5000, check_27);
            return;
        }
        if last.is_null() && !ASKED27.get() && library::runtime_state() == "ready" {
            ASKED27.set(true);
            ui::task(|| api::post("/api/macos27/check", ""), |_| ui::after(MACOS27, 5000, check_27));
            return;
        }
        let on = last.b("macos27") && (last.b("removed") || last.b("has26"));
        ui::show(Id::Remove26, on);
        if !on { return; }
        let frees = last.n("frees_mb");
        let mut note = if last.b("removed") {
            format!("Removed. WSM gives the {} back to Windows the next time no Mac app is open.", gb(frees))
        } else {
            format!("macOS 27 was built from macOS 26, which is still on the disk{}{}",
                    if frees > 0.0 { format!(" and takes {}.", gb(frees)) } else { ".".into() },
                    if last.b("recovery_file") { "" } else { " It stays: this runtime can't start Recovery without it." })
        };
        ui::show(Id::Remove26Go, !last.b("removed"));
        ui::enable(Id::Remove26Go, last.b("recovery_file"));
        if !last.s("error").is_empty() { note += &format!(" ({})", last.s("error")); }
        ui::set_text(Id::Remove26Note, &note);
    });
}

fn remove_26() {
    if !ask("Remove macOS 26?\n\nFiles you kept in macOS 26 are deleted, and you can't go back to macOS 26 again without reinstalling. macOS 27, its apps and files stay, and so does Recovery.") { return; }
    ui::task(|| api::post("/api/macos27/remove-26", &json!({ "confirm": true }).to_string()), |r| {
        if !r.ok() { toast(&r.error_or("Couldn't start removing macOS 26."), Tone::Bad); return; }
        toast("Removing macOS 26…", Tone::Ok);
        ui::after(MACOS27, 1000, check_27);
    });
}

/// Building macOS 27, on a macOS 26 runtime with GPU graphics: hours, with restarts. The step
/// reached survives a restart of WSM or Windows.
struct BuildRow { shown: bool, action: Option<&'static str>, note: String, again: u32 }

fn build_row(b: &Value, last: &Value, runtime: &str) -> BuildRow {
    let r = |shown, action, note: String, again| BuildRow { shown, action, note, again };
    if b.b("busy") && !b.s("job").is_empty() && b.s("job") != "build" { return r(false, None, String::new(), 5000); }
    if b.b("busy") || b.s("state") == "running" {
        let detail = if b.s("detail").is_empty() { String::new() } else { format!(" ({})", b.s("detail")) };
        return r(true, None, format!("Building macOS 27, step {} of {}: {}…{detail} You can close this window; WSM carries on.",
                                     b.n("index") + 1.0, b.n("count"), b.s("label")), 15000);
    }
    match b.s("state") {
        "done" => r(last.b("macos27"), None, "macOS 27 is built and starts by itself.".into(), 0),
        "failed" => {
            let meanwhile = if !["firstboot", "finish"].contains(&b.s("step")) { "macOS 26 keeps working. " }
                else if b.b("on26") { "" } else { "Go back to macOS 26 below to keep working meanwhile. " };
            r(true, Some("Try again"), format!("The build stopped at \"{}\": {} {meanwhile}Try again carries on from this step.", b.s("label"), b.s("error")), 0)
        }
        _ => {
            let on26 = !last.b("macos27") && last.s("version").starts_with("26.");
            r(on26 && !b.b("on26") && runtime == "ready", Some("Build macOS 27"),
              "Experimental. Builds macOS 27 next to this macOS 26: about 30 GB download, 100 GB free space, a few hours. macOS 26 stays until you remove it.".into(), 0)
        }
    }
}

fn check_build() {
    if view() == View::Setup { return; }
    ui::task(|| Some((api::get("/api/macos27/build")?, api::get("/api/macos27/status")?)), |r| {
        let Some((b, s)) = r else { return };
        let last = &s["last"];
        show_switch(&b, last);
        let row = build_row(&b, last, &library::runtime_state());
        ui::show(Id::Build27, row.shown);
        if !row.note.is_empty() { ui::set_text(Id::Build27Note, &row.note); }
        ui::show(Id::Build27Go, row.action.is_some());
        if let Some(a) = row.action { ui::set_text(Id::Build27Go, a); }
        if row.again > 0 { ui::after(BUILD27, row.again, check_build); }
    });
}

fn build_27() {
    if !ask("Build macOS 27?\n\nWSM downloads Apple's macOS 27.2 (27 GB) and Liberator inside macOS 26 and builds macOS 27 next to it. It takes a few hours; macOS restarts a few times and Mac apps are slow meanwhile. macOS 27 needs GPU acceleration.\n\nmacOS 26 and its files stay. If the build stops, macOS 26 keeps working.") { return; }
    if !ask("Liberator is made by nullmoth and is free for noncommercial use only (PolyForm Noncommercial License 1.0.0). WSM downloads it from its official release and checks it.\n\nDo you accept Liberator's license?") { return; }
    begin_27("/api/macos27/build", json!({ "confirm": true, "license": true }).to_string(), "Building macOS 27…", "Couldn't start building macOS 27.");
}

fn begin_27(path: &'static str, body: String, started: &'static str, failed: &'static str) {
    ui::task(move || api::post(path, &body), move |r| {
        if !r.ok() { toast(&r.error_or(failed), Tone::Bad); return; }
        toast(started, Tone::Ok);
        ui::after(BUILD27, 1000, check_build);
    });
}

/// macOS 26 and 27 share the disk: Settings changes which one starts, and WSM checks that it did.
/// Apps of 26 are copied into 27 once by themselves; the button does it again.
fn switch_note(b: &Value, last: &Value, switching: bool) -> String {
    let or = |s: &str, other: &str| if s.is_empty() { other.to_string() } else { s.to_string() };
    let mut note = if switching { format!("{}… This takes a few minutes.", or(b.s("detail"), "Starting macOS")) }
        else if b.b("on26") { "This Mac runs macOS 26 again. macOS 27, its apps and files are still on the disk.".into() }
        else if b.b("can_go_26") { "Faster, and the one to use for Xcode. macOS 27, its apps and files stay, so you can switch again.".into() }
        else if last.b("has26") { "macOS 26 is on the disk, but this runtime was made before WSM kept its start-up files, so WSM can't start it.".into() }
        else { "macOS 26 was removed from this runtime. Going back needs a new installation of macOS 26.".to_string() };
    if !b.s("job_error").is_empty() && !b.b("busy") { note += &format!(" ({})", b.s("job_error")); }
    note
}

fn apps_note(b: &Value, copying: bool) -> String {
    let a = &b["apps"];
    if copying { return format!("Bringing your apps from macOS 26{}…", if b.s("detail").is_empty() { String::new() } else { format!(": {}", b.s("detail")) }); }
    if a.is_null() { return "WSM copies the apps you had in macOS 26, with their settings, once macOS 27 has started.".into(); }
    if !a.s("error").is_empty() { return format!("The apps couldn't be copied: {}", a.s("error")); }
    let (n, no_room, failed) = (a.n("brought"), a.s("no_room"), a.s("failed"));
    if n == 0.0 && no_room.is_empty() && failed.is_empty() { return "macOS 27 has all the apps you had in macOS 26.".into(); }
    let mut note = format!("{} copied into macOS 27. You may have to sign in to them again.", if n == 1.0 { "1 app was".into() } else { format!("{n} apps were") });
    if !no_room.is_empty() { note += &format!(" Not enough space for: {no_room}."); }
    if !failed.is_empty() { note += &format!(" Couldn't be copied: {failed}."); }
    note
}

fn show_switch(b: &Value, last: &Value) {
    let busy = b.b("busy");
    let switching = busy && ["to26", "to27"].contains(&b.s("job"));
    let is27 = last.b("macos27") && !b.b("on26");
    let to = if switching { if b.s("job") == "to26" { "26" } else { "27" } } else if b.b("on26") { "27" } else { "26" };
    let can = b.b("on26") || b.b("can_go_26");
    ui::show(Id::Switch, switching || can || is27);
    ui::set_text(Id::Switch, if to == "26" { "Go back to macOS 26" } else { "Switch to macOS 27" });
    ui::set_text(Id::SwitchGo, if to == "26" { "Go back to 26" } else { "Switch to 27" });
    ui::show(Id::SwitchGo, !switching && can);
    ui::enable(Id::SwitchGo, !busy);
    ui::set_text(Id::SwitchNote, &switch_note(b, last, switching));
    let error = if busy { "" } else { b.s("job_error") };
    let before = with(|s| { s.switch_to = to; std::mem::replace(&mut s.switch_error, error.into()) });
    if !error.is_empty() && error != before { toast(error, Tone::Bad); }

    let copying = busy && b.s("job") == "apps";
    ui::show(Id::Apps27, copying || (is27 && last.b("has26")));
    ui::show(Id::Apps27Go, !copying);
    ui::enable(Id::Apps27Go, !busy);
    ui::set_text(Id::Apps27Note, &apps_note(b, copying));
}

fn switch_macos() {
    let to = with(|s| s.switch_to);
    if !ask(if to == "26" { "Go back to macOS 26?\n\nmacOS restarts, so save your work in Mac apps first. Your macOS 26 is as you left it: apps and files you added in macOS 27 stay in macOS 27. Nothing is deleted, and you can switch again here.\n\nIf macOS 26 doesn't start, WSM goes back to macOS 27 by itself." }
            else { "Switch to macOS 27?\n\nmacOS restarts, so save your work in Mac apps first. Nothing is deleted, and you can go back here." }) { return; }
    begin_27("/api/macos27/switch", json!({ "confirm": true, "to": to }).to_string(),
             if to == "26" { "Switching to macOS 26…" } else { "Switching to macOS 27…" }, "Couldn't switch macOS.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_keep_the_current_value() {
        assert_eq!(choices(&[2, 4, 6, 8], 2, 6, 4), [2, 4, 6]);
        assert_eq!(choices(&[2, 4, 6, 8], 2, 4, 7), [2, 4, 7]);
        assert_eq!((memory_label(5120), memory_label(4608)), ("5 GB (default)".into(), "4.5 GB".into()));
        assert_eq!((ratio_of("3440x1440"), ratio_of("1x1")), (Some("21:9"), None));
    }

    #[test]
    fn a_new_password_is_checked() {
        assert_eq!(password_problem("abcdefgh", "abcdefgh"), None);
        assert_eq!(password_problem("abcdefgh", "abcdefg"), Some("Passwords do not match."));
        for bad in ["short", "pässwörd", "tab\tinside", &"x".repeat(129)] { assert!(password_problem(bad, bad).unwrap().starts_with("Use 8"), "{bad}"); }
    }

    #[test]
    fn usb_devices_are_named() {
        assert_eq!(usb_name(&json!({ "auto": true, "vendor": 1452, "product": 4776, "attached": true })), "iPhone or iPad · 05ac:12a8 · in macOS");
        assert_eq!(usb_name(&json!({ "kind": "bluetooth", "vendor": 2652, "product": 1 })), "Bluetooth adapter · 0a5c:0001");
    }

    #[test]
    fn the_macos_27_rows_follow_the_build() {
        let on26 = json!({ "version": "26.7" });
        let idle = build_row(&json!({ "state": "" }), &on26, "ready");
        assert!(idle.shown && idle.action == Some("Build macOS 27"));
        assert!(!build_row(&json!({}), &on26, "paused").shown);
        assert!(!build_row(&json!({}), &Value::Null, "ready").shown);
        let running = build_row(&json!({ "busy": true, "job": "build", "index": 2, "count": 9, "label": "Downloading" }), &on26, "ready");
        assert!(running.shown && running.action.is_none() && running.again == 15000 && running.note.contains("step 3 of 9: Downloading…"));
        assert!(!build_row(&json!({ "busy": true, "job": "to26" }), &on26, "ready").shown);
        let failed = build_row(&json!({ "state": "failed", "step": "finish", "label": "L", "error": "E" }), &on26, "ready");
        assert!(failed.action == Some("Try again") && failed.note.contains("Go back to macOS 26 below"));
        assert_eq!(apps_note(&json!({ "apps": { "brought": 1, "no_room": "X", "failed": "" } }), false),
                   "1 app was copied into macOS 27. You may have to sign in to them again. Not enough space for: X.");
        assert!(apps_note(&json!({ "apps": null }), false).starts_with("WSM copies"));
        assert!(switch_note(&json!({ "job_error": "E" }), &json!({ "has26": true }), false).ends_with("(E)"));
    }

    #[test]
    fn graphics_say_why() {
        assert!(graphics_note(&json!({ "mode": "reims-vgpu", "gpu": "G", "gpu_lost": 1 })).ends_with("switches to compatible graphics."));
        assert!(graphics_note(&json!({ "mode": "vmware-svga", "fallback": { "reason": "device-lost" } })).ends_with("twice."));
    }
}
