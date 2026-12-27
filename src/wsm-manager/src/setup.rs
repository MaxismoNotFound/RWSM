//! First-time setup. The user picks a runtime, presses Install (which is also the acceptance of
//! Apple's license, stated right above the button) and watches progress.
//! Every technical step (download, disks, installer, macOS first boot) happens out of sight.
use crate::api::{self, Json};
use crate::draw::{self, center, rect};
use crate::i18n::{tr, SEP};
use crate::ui::{self, dp, font, h, Deco, Font, Kind, Layout, Tone};
use crate::{go, library, view, Id, View};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step { Welcome, Runtime, Review, Install, Done }
const STEPS: [&str; 4] = ["Welcome", "Runtime", "Review", "Install"];

/// The checklist the ring walks through, and the overall percent where each phase starts.
const PHASES: [(&str, u32); 5] = [("Preparing this PC", 0), ("Getting macOS", 8), ("Installing macOS", 30), ("First start", 75), ("Finishing touches", 92)];

const POLL: usize = 200;
const TURN: usize = 201;
const LICENSE: &str = "https://www.apple.com/legal/sla/";

enum Item {
    Text(HWND, i32),            // and the space above it
    Row(Vec<HWND>, i32),
    Notice(HWND, bool),         // a warning, or (true) an error
    Choice(HWND),
    Features(Vec<(char, HWND, HWND)>),
    Facts(Vec<(HWND, HWND)>),
    Progress,
    Mark,
}

#[derive(Default)]
struct State { items: Vec<Item>, plan: Option<Value>, progress: Value }

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
    static STEP: Cell<Step> = const { Cell::new(Step::Welcome) };
    static ASKED: Cell<u32> = const { Cell::new(0) };    // the newest step asked for, while its page loads
    static ANGLE: Cell<u32> = const { Cell::new(0) };
    static RAIL: Cell<HWND> = const { Cell::new(null_mut()) };
    static BODY: Cell<HWND> = const { Cell::new(null_mut()) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R { S.with_borrow_mut(f) }

pub fn create() {
    let p = ui::create_pane("Set up WSM");
    RAIL.set(p);
    ui::create(p, Id::StepName(90), Kind::Text(Font::Heading, Tone::Ink), "Set up WSM", true);
    ui::create(p, Id::StepName(91), Kind::Text(Font::Body, Tone::Soft), "A few minutes now, then Mac apps just open.", true);
    ui::create(p, Id::StepName(92), Kind::Text(Font::Small, Tone::Soft), "Language", true);
    ui::create(p, Id::SetupLanguage, Kind::Combo, "", true);
    crate::fill_languages(Id::SetupLanguage);
    for (i, s) in STEPS.iter().enumerate() { ui::create(p, Id::StepName(i), Kind::Text(Font::Strong, Tone::Faint), s, true); }
    ui::create(p, Id::StepName(93), Kind::Text(Font::Small, Tone::Faint), "macOS runs out of sight. You only ever see your apps.", true);
    BODY.set(ui::create_pane("Set up WSM"));
}

/// Opens where setup is: an installation that is already running shows its progress.
pub fn start() {
    with(|s| s.plan = None);
    show(Step::Welcome);
    ui::task(|| api::get("/api/setup/progress"), |s| {
        if view() == View::Setup && !["", "idle", "failed", "ready"].contains(&s.s("state")) { show(Step::Install); }
    });
}

fn installed() -> bool { !["", "unknown", "not_installed"].contains(&library::runtime_state().as_str()) }

// ---------- the steps ----------
fn text(id: Id, f: Font, t: Tone, s: &str) -> HWND { ui::create(BODY.get(), id, Kind::Text(f, t), s, false) }
fn heading(s: &str) -> Item { Item::Text(text(Id::StepName(80), Font::Big, Tone::Ink, s), 0) }
fn lede(s: &str) -> Item { Item::Text(text(Id::None, Font::Body, Tone::Soft, s), dp(8)) }
fn fine(s: &str) -> Item { Item::Text(text(Id::None, Font::Small, Tone::Soft, s), dp(10)) }
fn button(id: Id, kind: Kind, s: &str) -> HWND { ui::create(BODY.get(), id, kind, s, false) }
fn notice(id: Id, bad: bool, s: &str) -> Item { Item::Notice(ui::create(BODY.get(), id, Kind::Text(Font::Body, Tone::Ink), s, true), bad) }

fn show(step: Step) {
    ASKED.set(ASKED.get() + 1);
    if step == Step::Review && with(|s| s.plan.is_none()) {
        let asked = ASKED.get();
        ui::task(|| api::get("/api/setup/plan"), move |plan| {
            with(|s| s.plan = Some(plan.unwrap_or_else(|| json!({}))));
            if ASKED.get() == asked { show(Step::Review); }
        });
        return;
    }
    ui::cancel(POLL);
    ui::cancel(TURN);
    STEP.set(step);
    let done = if step == Step::Done { STEPS.len() } else { step as usize };
    for i in 0..STEPS.len() { ui::set_tone(h(Id::StepName(i)), if i == done { Tone::Ink } else if i < done { Tone::Soft } else { Tone::Faint }); }
    ui::destroy_children(BODY.get());
    let items = match step {
        Step::Welcome => welcome(),
        Step::Runtime => runtime(),
        Step::Review => review(&with(|s| s.plan.clone()).unwrap_or_default()),
        Step::Install => install(),
        Step::Done => vec![
            Item::Mark, heading("You're all set"),
            lede("The macOS runtime is ready. Open any .dmg, .pkg or .zip, or drop it on WSM, and it installs with an icon on your Desktop."),
            Item::Row(vec![button(Id::Next, Kind::Primary, "Open WSM")], dp(26)),
        ],
    };
    with(|s| s.items = items);
    crate::layout();
    if step == Step::Install { poll(); } else { ui::focus(Id::Next); }
    ui::announce(Id::StepName(80));
}

fn welcome() -> Vec<Item> {
    let feature = |glyph, name: &str, about: &str| (glyph, text(Id::None, Font::Strong, Tone::Ink, name), text(Id::None, Font::Small, Tone::Soft, about));
    let mut foot = vec![button(Id::Next, Kind::Primary, "Get started")];
    let page = vec![
        Item::Mark, heading("Mac apps, at home on Windows"),
        lede("WSM quietly adds a macOS runtime to this PC. Install a Mac app once and it opens like any Windows app."),
        Item::Features(vec![
            feature('\u{E737}', "Its own window", "Each app on your desktop, never a Mac screen."),
            feature('\u{E8FC}', "Start and taskbar", "Desktop icons, Start entries, pin to the taskbar."),
            feature('\u{E708}', "Rests when idle", "Sleeps when you're done, wakes in seconds."),
        ]),
    ];
    if installed() { foot.push(button(Id::Back, Kind::Quiet, "Back")); }   // here to repair: the library is still there
    page.into_iter().chain([Item::Row(foot, dp(26))]).collect()
}

fn runtime() -> Vec<Item> {
    let choice = |id, name: &str, tag: &str, about: &str| ui::create(BODY.get(), id, Kind::Choice, &format!("{name}{SEP}{tag}{SEP}{about}"), false);
    let page = vec![
        heading("Choose a runtime"), lede("You can change this later in Settings."),
        Item::Choice(choice(Id::Choice(0), "Full compatibility", "Recommended", "Every macOS framework and service. Runs the widest range of apps. Uses about 5 GB of memory while Mac apps are open.")),
        Item::Choice(choice(Id::Choice(1), "Lightweight", "Later", "Starts faster and uses less memory, for apps that need less of macOS.")),
        Item::Row(vec![button(Id::Next, Kind::Primary, "Continue"), button(Id::Back, Kind::Quiet, "Back")], dp(26)),
    ];
    ui::check(Id::Choice(0), true);
    ui::enable(Id::Choice(1), false);
    page
}

/// 40000000000 -> "40 GB"
fn gb(bytes: f64) -> String {
    let s = format!("{:.1}", bytes / 1e9);
    format!("{} GB", s.strip_suffix(".0").unwrap_or(&s))
}

fn or<'a>(s: &'a str, other: &'a str) -> &'a str { if s.is_empty() { other } else { s } }

fn needed(p: &Value) -> f64 { if p.n("disk_needed_bytes") > 0.0 { p.n("disk_needed_bytes") } else { 40e9 } }
fn low_space(p: &Value) -> bool { p["free_bytes"].is_number() && p.n("free_bytes") < needed(p) }
fn no_hypervisor(p: &Value) -> bool { p["whpx_ready"] == Value::Bool(false) }

/// macOS installs and runs from many small reads and writes: on a hard disk or USB drive setup
/// takes about twice as long and apps open far slower afterwards.
fn slow_drive(p: &Value) -> Option<String> {
    let what = match p.s("drive_kind") { "usb" => "a USB drive", "hdd" => "a hard disk", _ => return None };
    let better = if p.s("fast_drive").is_empty() { " An SSD with enough free space makes setup and macOS much faster.".to_string() } else {
        format!(" {} is {} with {} free: choose a folder there with \"Choose storage location…\" for the fastest setup.", p.s("fast_drive"),
                if p.s("fast_drive_kind") == "nvme" { "an NVMe SSD" } else { "an SSD" }, gb(p.n("fast_drive_free")))
    };
    Some(format!("{} is {what}. Setup takes about twice as long on it, and Mac apps open noticeably slower afterwards.{better}", or(p.s("drive"), "This drive")))
}

fn review(p: &Value) -> Vec<Item> {
    let reuse = p.b("reuse_installer");
    let mut page = vec![heading("Ready when you are"),
        lede(if reuse { "Everything needed is already on this PC, so nothing will be downloaded." } else { "The runtime is downloaded directly from Apple." })];
    let fact = |name: &str, value: &str| (ui::create(BODY.get(), Id::None, Kind::Text(Font::Body, Tone::Soft), name, true),
                                          ui::create(BODY.get(), Id::None, Kind::Text(Font::Strong, Tone::Ink), value, true));
    let mut facts = vec![
        fact("Runtime", or(p.s("macos_name"), "macOS Tahoe")),
        fact("Download", &if reuse { "Nothing".into() } else { gb(p.n("download_bytes")) }),
        fact("Space needed", &format!("About {} on {} during setup, about 20 GB afterwards", gb(needed(p)), or(p.s("drive"), "F:"))),
        fact("Free space", &if p.n("free_bytes") > 0.0 { gb(p.n("free_bytes")) } else { "—".into() }),
    ];
    let kind = match p.s("drive_kind") { "nvme" => "NVMe SSD (fast)", "ssd" => "SSD (fast)", "hdd" => "Hard disk (slow)", "usb" => "USB drive (slow)", _ => "" };
    if !kind.is_empty() { facts.push(fact("Drive", kind)); }
    page.push(Item::Facts(facts));
    if !p.s("storage_notice").is_empty() { page.push(notice(Id::None, false, p.s("storage_notice"))); }
    if let Some(slow) = slow_drive(p) { page.push(notice(Id::None, false, &slow)); }
    page.push(fine(&format!("Runtime storage: {}", or(p.s("storage_path"), or(p.s("drive"), "Default location")))));
    let mut places = vec![button(Id::ChooseStorage, Kind::Push, "Choose storage location…")];
    if p.b("storage_custom") { places.push(button(Id::DefaultStorage, Kind::Push, "Use default location")); }
    if !reuse {
        places.push(button(Id::ChooseInstaller, Kind::Push, "Use an installer I already have…"));
        ui::set_tip(Id::ChooseInstaller, "A macOS offline installer WSM downloaded before, on this PC or another one");
    }
    places.push(button(Id::OpenExisting, Kind::Push, "Open an existing runtime…"));
    ui::set_tip(Id::OpenExisting, "A macOS runtime made by WSM before: moved from another PC or drive, or a backup");
    page.push(Item::Row(places, dp(10)));
    let minutes = if p.n("minutes") > 0.0 { p.n("minutes") } else { 45.0 };
    page.push(lede(&format!("Takes about {minutes} minutes. Keep using your PC meanwhile; keep it plugged in and awake.")));
    page.push(fine("By selecting Install you agree to Apple's"));
    page.push(Item::Row(vec![button(Id::License, Kind::Link, "macOS Software License Agreement")], 0));
    page.push(Item::Text(text(Id::None, Font::Small, Tone::Soft, "WSM downloads macOS directly from Apple and never redistributes it."), 0));
    if p.b("emulated") {
        page.push(notice(Id::None, false, "This PC has an ARM processor. Windows can't run Intel macOS directly on it, so WSM emulates the processor: setup takes several hours and apps run several times slower than on an Intel or AMD PC."));
    }
    if no_hypervisor(p) {
        page.push(notice(Id::None, true, or(p.s("whpx_problem"), "Windows Hypervisor Platform is not available. Turn it on in Windows Features and restart Windows. If it still does not work, check virtualization in BIOS/UEFI and ensure the Windows hypervisor can start.")));
    }
    if low_space(p) {
        page.push(notice(Id::None, true, &format!("There isn't enough free space on {}: setup needs about {} and {} is free. Free some space or choose another storage location.",
                                                  or(p.s("drive"), "this drive"), gb(needed(p)), gb(p.n("free_bytes")))));
    }
    page.push(notice(Id::SetupError, true, ""));
    ui::show(Id::SetupError, false);
    let mut foot = vec![button(Id::Next, Kind::Primary, "Install")];
    ui::enable(Id::Next, !low_space(p) && !no_hypervisor(p));
    if no_hypervisor(p) { foot.push(button(Id::Again, Kind::Push, "Check again")); }
    foot.push(button(Id::Back, Kind::Quiet, "Back"));
    page.push(Item::Row(foot, dp(20)));
    page
}

fn install() -> Vec<Item> {
    with(|s| s.progress = json!({ "percent": 0 }));
    let page = vec![heading("Installing the macOS runtime"), lede("You can close this window. Installation carries on in the background."), Item::Progress];
    ui::create(BODY.get(), Id::Percent, Kind::Centered(Font::Big, Tone::Ink), "0%", false);
    ui::create(BODY.get(), Id::RingTitle, Kind::Centered(Font::Small, Tone::Soft), "Starting", false);
    for (i, (name, _)) in PHASES.iter().enumerate() { text(Id::Phase(i), Font::Body, Tone::Faint, name); }
    let rest = [
        Item::Text(text(Id::Detail, Font::Body, Tone::Soft, ""), dp(18)),
        notice(Id::SetupError, true, ""),
        Item::Row(vec![button(Id::Again, Kind::Primary, "Try again"), button(Id::SaveReport, Kind::Quiet, "Save diagnostic report")], dp(18)),
    ];
    for id in [Id::SetupError, Id::Again, Id::SaveReport] { ui::show(id, false); }
    page.into_iter().chain(rest).collect()
}

// ---------- layout ----------
pub fn layout(c: &RECT, on: bool) {
    let rail = dp(300);
    ui::place_pane(RAIL.get(), on.then_some(rect(0, 0, rail, c.bottom)));
    ui::place_pane(BODY.get(), on.then_some(rect(rail, 0, c.right - rail, c.bottom)));
    if !on { return; }

    let mut l = Layout::new(RAIL.get());
    let (x, w) = (dp(28), rail - dp(56));
    l.deco(Deco::Panel(rect(0, 0, rail, l.h)));
    l.deco(Deco::Logo(rect(x, dp(32), dp(56), dp(56))));
    let mut y = dp(104);
    y += l.text(h(Id::StepName(90)), x, y, w) + dp(4);
    y += l.text(h(Id::StepName(91)), x, y, w) + dp(16);
    y += l.text(h(Id::StepName(92)), x, y, w) + dp(4);
    l.put(h(Id::SetupLanguage), x, y, w, dp(32));
    y += dp(56);
    let now = if STEP.get() == Step::Done { STEPS.len() } else { STEP.get() as usize };
    for i in 0..STEPS.len() {
        let state = match i.cmp(&now) { std::cmp::Ordering::Less => 1, std::cmp::Ordering::Equal => 0, _ => -1 };
        l.deco(Deco::Step(rect(x, y, dp(26), dp(26)), i + 1, state));
        if i + 1 < STEPS.len() { l.deco(Deco::Line(rect(x + dp(13), y + dp(28), 1, dp(14)))); }
        let t = ui::natural_size(h(Id::StepName(i)));
        l.put(h(Id::StepName(i)), x + dp(40), y + (dp(26) - t.1) / 2, t.0.min(w - dp(40)), t.1);
        y += dp(44);
    }
    let foot = draw::measure(&tr("macOS runs out of sight. You only ever see your apps."), font(Font::Small), w).1;
    l.text(h(Id::StepName(93)), x, (l.h - foot - dp(24)).max(y), w);
    l.finish();

    let mut l = Layout::new(BODY.get());
    let (x, w) = (dp(48), (l.w - dp(104)).min(dp(720)));
    l.y = dp(44);
    let items = with(|s| std::mem::take(&mut s.items));
    for i in &items { layout_item(&mut l, i, x, w); }
    with(|s| s.items = items);
    l.y += dp(32);
    l.finish();
}

fn layout_item(l: &mut Layout, item: &Item, x: i32, w: i32) {
    match item {
        Item::Text(t, gap) => { l.y += gap; l.y += l.text(*t, x, l.y, w); }
        Item::Row(controls, gap) => {
            let used = l.row(controls, x, l.y + gap, x + w);
            if used > 0 { l.y += gap + used; }
        }
        Item::Notice(t, bad) => if ui::is_shown(*t) {
            let y = l.y + dp(14);
            let th = l.text(*t, x + dp(14), y + dp(11), w - dp(28));
            l.deco(Deco::Notice(rect(x, y, w, th + dp(22)), *bad));
            l.y = y + th + dp(22);
        },
        Item::Choice(b) => {
            let about = tr(ui::source(*b).split(SEP).nth(2).unwrap_or(""));
            let hh = dp(62) + draw::measure(&about, font(Font::Body), w - dp(68)).1;
            l.y += dp(14);
            l.put(*b, x, l.y, w, hh);
            l.y += hh;
        }
        Item::Features(all) => {
            let cw = (w - dp(28)) / 3;
            let y = l.y + dp(24);
            let mut bottom = y;
            for (i, (glyph, name, about)) in all.iter().enumerate() {
                let cx = x + i as i32 * (cw + dp(14));
                l.deco(Deco::Glyph(rect(cx, y, dp(24), dp(24)), *glyph, Tone::Accent));
                let nh = l.text(*name, cx, y + dp(32), cw);
                bottom = bottom.max(y + dp(36) + nh + l.text(*about, cx, y + dp(36) + nh, cw));
            }
            l.y = bottom;
        }
        Item::Facts(all) => {
            let (top, label_w) = (l.y + dp(18), dp(150));
            let at = l.decos_len();
            let mut y = top;
            for (i, (name, value)) in all.iter().enumerate() {
                if i > 0 { l.deco(Deco::Line(rect(x + dp(16), y, w - dp(32), 1))); }
                let a = l.text(*name, x + dp(16), y + dp(9), label_w);
                y += a.max(l.text(*value, x + dp(16) + label_w, y + dp(9), w - label_w - dp(32))) + dp(18);
            }
            l.deco_at(at, Deco::Card(rect(x, top, w, y - top)));
            l.y = y;
        }
        Item::Mark => {
            let r = rect(x, l.y, dp(84), dp(84));
            if STEP.get() == Step::Done { l.deco(Deco::Tile(r, '\u{E73E}')); } else { l.deco(Deco::Logo(r)); }
            l.y += dp(104);
        }
        Item::Progress => {
            let p = with(|s| s.progress.clone());
            let ring = rect(x, l.y + dp(26), dp(184), dp(184));
            l.deco(Deco::Ring(ring, percent(&p), unknown_length(&p), ANGLE.get()));
            let (_, ph) = ui::natural_size(h(Id::Percent));
            let inner = center(&ring, dp(140), ph);
            l.put(h(Id::Percent), inner.left, inner.top - dp(10), dp(140), ph);
            l.put(h(Id::RingTitle), ring.left + dp(30), inner.top + ph - dp(6), dp(124), dp(36));
            let mut y = ring.top + dp(8);
            for (i, state) in phases(&p).into_iter().enumerate() {
                l.deco(Deco::Step(rect(ring.right + dp(40), y, dp(22), dp(22)), 0, state));
                let t = ui::natural_size(h(Id::Phase(i)));
                l.put(h(Id::Phase(i)), ring.right + dp(74), y + (dp(22) - t.1) / 2, t.0.min(w - dp(184 + 74)), t.1);
                y += dp(36);
            }
            l.y = ring.bottom;
        }
    }
}

// ---------- clicks ----------
/// A step's buttons go away with it, so they finish their own click first.
pub fn on_click(id: Id) {
    if view() == View::Setup { ui::post(ui::main_window() as isize, Box::new(move || click(id))); }
}

fn click(id: Id) {
    match (STEP.get(), id) {
        (Step::Welcome, Id::Next) => show(Step::Runtime),
        (Step::Welcome, Id::Back) => go(View::Library),
        (Step::Runtime, Id::Next) => show(Step::Review),
        (Step::Runtime, Id::Back) => show(Step::Welcome),
        (Step::Review, Id::Next) => begin(),
        (Step::Review, Id::Again) => { with(|s| s.plan = None); show(Step::Review); }
        (Step::Review, Id::Back) => show(Step::Runtime),
        (Step::Review, Id::ChooseStorage) => pick(id, "/api/setup/storage", ""),
        (Step::Review, Id::DefaultStorage) => pick(id, "/api/setup/storage/reset", "WSM couldn't change its storage location."),
        (Step::Review, Id::ChooseInstaller) => pick(id, "/api/setup/installer", ""),
        (Step::Review, Id::OpenExisting) => pick(id, "/api/setup/open-existing", ""),
        (Step::Review, Id::License) => unsafe {
            ShellExecuteW(ui::main_window(), null(), ui::wide(LICENSE).as_ptr(), null(), null(), SW_SHOWNORMAL);
        },
        (Step::Install, Id::Again) => {
            for id in [Id::SetupError, Id::Again, Id::SaveReport] { ui::show(id, false); }
            let body = json!({ "runtime": "full", "license_accepted": true, "retry": true }).to_string();
            ui::task(move || api::post("/api/setup/begin", &body), |_| if STEP.get() == Step::Install { poll() });
        }
        (Step::Install, Id::SaveReport) => ui::task(|| api::post("/api/diagnostics/export", ""), |r| {
            ui::say(Id::SetupError, &if r.ok() { format!("Report saved to {}", r.s("path")) } else { "Couldn't save the report.".into() });
        }),
        (Step::Done, Id::Next) => go(View::Library),
        _ => {}
    }
}

fn error(text: &str) {
    if text.is_empty() { return; }   // the user closed the dialog
    ui::show(Id::SetupError, true);
    ui::say(Id::SetupError, text);
}

/// The buttons that change what's reviewed. wsmd shows the dialog.
fn pick(id: Id, path: &'static str, failed: &'static str) {
    ui::enable(id, false);
    ui::task(move || api::post(path, ""), move |r| {
        if view() != View::Setup || STEP.get() != Step::Review { return; }
        if r.ok() {
            if id == Id::OpenExisting { go(View::Library); return; }   // the library starts it like an installed runtime
            with(|s| s.plan = None);
            show(Step::Review);
            return;
        }
        ui::enable(id, true);
        error(&r.error_or(failed));
    });
}

fn begin() {
    ui::enable(Id::Next, false);
    let body = json!({ "runtime": "full", "license_accepted": true }).to_string();
    ui::task(move || api::post("/api/setup/begin", &body), |r| {
        if view() != View::Setup || STEP.get() != Step::Review { return; }
        if r.as_ref().is_none_or(|v| v["ok"] == Value::Bool(false) && !v.s("error").is_empty()) {
            ui::enable(Id::Next, true);
            error(&r.error_or("WSM's background service isn't responding. Close and reopen WSM."));
            return;
        }
        show(Step::Install);
    });
}

// ---------- progress ----------
fn percent(p: &Value) -> u32 { p.n("percent").round().clamp(1.0, 100.0) as u32 }

/// Download progress belongs to individual files; copy progress is estimated from time.
/// Neither is a truthful percentage of the whole installation.
fn unknown_length(p: &Value) -> bool { ["downloading", "copying"].contains(&p.s("state")) }

/// For each phase: 1 done, 0 current, -1 to come.
fn phases(p: &Value) -> [i32; 5] {
    let at = match p.s("state") { "downloading" => 8, "installing" => 58, "first_boot" => 93, "finishing" => 97, "ready" => return [1; 5], _ => percent(p) };
    std::array::from_fn(|i| {
        let next = PHASES.get(i + 1).map_or(101, |n| n.1);
        if at >= next { 1 } else if at >= PHASES[i].1 { 0 } else { -1 }
    })
}

fn poll() {
    ui::task(|| api::get("/api/setup/progress"), |s| {
        if view() != View::Setup || STEP.get() != Step::Install { return; }
        let Some(s) = s else { ui::after(POLL, 2000, poll); return };
        ui::set_text(Id::Percent, &if unknown_length(&s) { "…".into() } else { format!("{}%", percent(&s)) });
        ui::set_text(Id::RingTitle, or(s.s("title"), "Working"));
        ui::set_text(Id::Detail, s.s("detail"));
        for (i, state) in phases(&s).into_iter().enumerate() { ui::set_tone(h(Id::Phase(i)), [Tone::Faint, Tone::Ink, Tone::Soft][(state + 1) as usize]); }
        let state = s.s("state").to_string();
        let turning = unknown_length(&s);
        with(|st| st.progress = s.clone());
        ui::ask_layout();
        if turning { turn(); }
        match state.as_str() {
            "failed" => {
                error(or(s.s("error"), "Setup stopped."));
                for id in [Id::Again, Id::SaveReport] { ui::show(id, true); }
                ui::cancel(TURN);
            }
            "ready" => ui::after(POLL, 700, || show(Step::Done)),
            _ => ui::after(POLL, 2000, poll),
        }
    });
}

/// Turns the ring while there's no percentage to show. It rests while WSM is in the background (#247)
/// or Windows' animations are off.
fn turn() {
    ui::after(TURN, 60, || {
        if view() != View::Setup || STEP.get() != Step::Install || !with(|s| unknown_length(&s.progress)) { return; }
        let mut animations = 1i32;
        let front = unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut animations as *mut _ as _, 0);
            GetForegroundWindow() == ui::main_window()
        };
        if front && animations != 0 { ANGLE.set((ANGLE.get() + 9) % 360); ui::ask_layout(); }
        turn();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_follow_the_state() {
        assert_eq!(phases(&json!({ "state": "downloading", "percent": 80 })), [1, 0, -1, -1, -1]);
        assert_eq!(phases(&json!({ "state": "preparing", "percent": 3 })), [0, -1, -1, -1, -1]);
        assert_eq!(phases(&json!({ "state": "first_boot" })), [1, 1, 1, 1, 0]);
        assert_eq!(phases(&json!({ "state": "ready", "percent": 100 })), [1; 5]);
    }

    #[test]
    fn the_plan_decides_whether_setup_can_start() {
        assert!(low_space(&json!({ "free_bytes": 39e9 })) && !low_space(&json!({})) && !low_space(&json!({ "free_bytes": 41e9 })));
        assert!(no_hypervisor(&json!({ "whpx_ready": false })) && !no_hypervisor(&json!({})));
        assert_eq!((gb(40e9), gb(17.26e9)), ("40 GB".into(), "17.3 GB".into()));
        assert!(slow_drive(&json!({ "drive": "D:", "drive_kind": "hdd", "fast_drive": "C:", "fast_drive_kind": "nvme", "fast_drive_free": 90e9 }))
            .unwrap().contains("C: is an NVMe SSD with 90 GB free"));
        assert!(slow_drive(&json!({ "drive_kind": "ssd" })).is_none());
    }
}
