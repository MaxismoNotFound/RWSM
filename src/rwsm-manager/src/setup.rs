//! First-time setup. The user picks a runtime, presses Install (which is also the acceptance of
//! Apple's license, stated right above the button) and watches progress.
//! Every technical step (download, disks, installer, macOS first boot) happens out of sight.
use rwsm_runtime::api::{self, Json};
use crate::i18n::tr;
use crate::ui::{self, accent, button, small, soft, strong, text, title};
use crate::{library, task, App, Cx, Page, Vx};
use serde_json::{json, Value};
use windows_reactor::*;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Step { #[default] Welcome, Runtime, Review, Install, Done }
const STEPS: [&str; 4] = ["Welcome", "Runtime", "Review", "Install"];

/// The checklist setup walks through, and the overall percent where each phase starts.
const PHASES: [(&str, u32); 5] = [("Preparing this PC", 0), ("Getting macOS", 8), ("Installing macOS", 30), ("First start", 75), ("Finishing touches", 92)];

const POLL: usize = 200;
const LICENSE: &str = "https://www.apple.com/legal/sla/";

#[derive(Default)]
pub struct State {
    step: Step,
    asked: u32,             // the newest step asked for, while its page loads
    plan: Option<Value>,
    progress: Value,
    error: String,
    waiting: bool,          // for the answer to a click
}

/// Opens where setup is: an installation that is already running shows its progress.
pub fn start(a: &mut App, cx: &Cx) {
    a.setup.plan = None;
    show(a, cx, Step::Welcome);
    task(cx, || api::get("/api/setup/progress"), |a, cx, s| {
        if a.page == Page::Setup && !["", "idle", "failed", "ready"].contains(&s.s("state")) { show(a, cx, Step::Install); }
    });
}

fn show(a: &mut App, cx: &Cx, step: Step) {
    a.setup.asked += 1;
    a.setup.waiting = false;
    if step == Step::Review && a.setup.plan.is_none() {
        let asked = a.setup.asked;
        task(cx, || api::get("/api/setup/plan"), move |a, cx, plan| {
            a.setup.plan = Some(plan.unwrap_or_else(|| json!({})));
            if a.setup.asked == asked { show(a, cx, Step::Review); }
        });
        return;
    }
    a.cancel(POLL);
    a.setup.step = step;
    a.setup.error.clear();
    if step == Step::Install { a.setup.progress = json!({ "percent": 0 }); poll(a, cx); }
    a.focus_page(cx, |a| a.focus.clone());
}

// ---------- the steps ----------
pub fn view(a: &App, cx: &mut Vx) -> View {
    let s = &a.setup;
    let done = if s.step == Step::Done { STEPS.len() } else { s.step as usize };
    let mut rail: Vec<View> = vec![
        ui::logo(56.0),
        strong("Set up RWSM").font_size(20.0).into(),
        soft("A few minutes now, then Mac apps just open.").into(),
        crate::languages(cx).header(small("Language")).horizontal_alignment(HorizontalAlignment::Stretch).margin(Thickness::new(0.0, 8.0, 0.0, 16.0)).into(),
    ];
    rail.extend(STEPS.iter().enumerate().map(|(i, name)| mark(name, &(i + 1).to_string(), 0 - (i as i32 - done as i32).signum())));
    let rail = Grid::new().rows([GridLength::STAR, GridLength::Auto]).children((
        ui::column(12.0, rail),
        small("macOS runs out of sight. You only ever see your apps.").grid_row(1),
    ));
    let page = match s.step {
        Step::Welcome => welcome(a, cx),
        Step::Runtime => runtime(a, cx),
        Step::Review => review(a, cx, s.plan.as_ref().unwrap_or(&Value::Null)),
        Step::Install => install(a, cx),
        Step::Done => vec![
            ui::logo(84.0), title("You're all set").into(),
            soft("The macOS runtime is ready. Open any .dmg, .pkg or .zip, or drop it on RWSM, and it installs with an icon on your Desktop.").into(),
            foot(vec![accent(cx, "Open RWSM", |a, c| a.go(c, Page::Library)).element_ref(&a.focus).into()]),
        ],
    };
    let page = ScrollViewer::new().content(ui::column(12.0, page).width((a.width - 300.0 - 112.0).clamp(400.0, 720.0)).horizontal_alignment(HorizontalAlignment::Left).margin(Thickness::new(48.0, 28.0, 48.0, 32.0)));
    Grid::new().columns([GridLength::Pixel(300.0), GridLength::STAR]).children((
        Border::new().background(ThemeBrush::CardBackground).padding(Thickness::new(28.0, 16.0, 28.0, 24.0)).content(rail),
        // Its own for each step, so a step opens at its top.
        Grid::new().grid_column(1).keyed_children([keyed(s.step as usize, page)]),
    )).into()
}

/// One step of a list: 1 done, 0 current, -1 to come.
fn mark(name: &str, number: &str, state: i32) -> View {
    let badge = Border::new().width(24.0).height(24.0).corner_radius(12.0);
    let center = |t: TextBlock| t.horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center).font_size(12.0);
    let badge = if state > 0 { badge.background(ThemeBrush::Accent).content(FontIcon::new().glyph("\u{E73E}").font_size(12.0).foreground(ThemeBrush::SolidBackground)) }
        else { badge.border_thickness(1.5).border_brush(if state == 0 { ThemeBrush::Accent } else { ThemeBrush::CardStroke }).content(center(TextBlock::new().text(number))) };
    let name = if state == 0 { strong(name) } else { text(name).opacity(if state > 0 { ui::SOFT } else { 0.5 }) };
    ui::line(12.0, vec![badge.into(), name.vertical_alignment(VerticalAlignment::Center).into()]).into()
}

fn foot(buttons: Vec<View>) -> View { ui::line(8.0, buttons).margin(Thickness::new(0.0, 14.0, 0.0, 0.0)).into() }

fn welcome(a: &App, cx: &Vx) -> Vec<View> {
    let features = [
        ("\u{E737}", "Its own window", "Each app on your desktop, never a Mac screen."),
        ("\u{E8FC}", "Start and taskbar", "Desktop icons, Start entries, pin to the taskbar."),
        ("\u{E708}", "Rests when idle", "Sleeps when you're done, wakes in seconds."),
    ].iter().enumerate().map(|(i, (glyph, name, about))| ui::column(6.0, vec![
        FontIcon::new().glyph(glyph).font_size(24.0).foreground(ThemeBrush::AccentText).horizontal_alignment(HorizontalAlignment::Left).into(),
        strong(name).into(), small(about).into(),
    ]).grid_column(i as i32).into()).collect::<Vec<View>>();
    let mut buttons = vec![accent(cx, "Get started", |a, c| show(a, c, Step::Runtime)).element_ref(&a.focus).into()];
    // Here to repair: the library is still there.
    if !["", "unknown", "not_installed"].contains(&a.lib.runtime.as_str()) { buttons.push(button(cx, "Back", |a, c| a.go(c, Page::Library)).into()); }
    vec![
        ui::logo(84.0), title("Mac apps, at home on Windows").into(),
        soft("RWSM quietly adds a macOS runtime to this PC. Install a Mac app once and it opens like any Windows app.").into(),
        Grid::new().columns([GridLength::STAR; 3]).column_spacing(16.0).margin(Thickness::new(0.0, 14.0, 0.0, 0.0)).children(features).into(),
        foot(buttons),
    ]
}

fn runtime(a: &App, cx: &Vx) -> Vec<View> {
    let choice = |name: &str, tag: &str, about: &str, on: bool| ui::panel(
        RadioButton::new().group_name("runtime").is_checked(on).is_enabled(on).margin(Thickness::xy(16.0, 10.0)).automation_name(format!("{}, {}", tr(name), tr(tag)))
            .content(ui::column(4.0, vec![ui::line(10.0, vec![strong(name).into(), small(tag).vertical_alignment(VerticalAlignment::Center).into()]).into(), soft(about).into()])));
    vec![
        title("Choose a runtime").into(), soft("You can change this later in Settings.").into(),
        choice("Full compatibility", "Recommended", "Every macOS framework and service. Runs the widest range of apps. Uses about 5 GB of memory while Mac apps are open.", true),
        choice("Lightweight", "Later", "Starts faster and uses less memory, for apps that need less of macOS.", false),
        foot(vec![accent(cx, "Continue", |a, c| show(a, c, Step::Review)).element_ref(&a.focus).into(), button(cx, "Back", |a, c| show(a, c, Step::Welcome)).into()]),
    ]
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

fn review(a: &App, cx: &Vx, p: &Value) -> Vec<View> {
    let reuse = p.b("reuse_installer");
    let mut facts = vec![
        ("Runtime", or(p.s("macos_name"), "macOS Tahoe").to_string()),
        ("Download", if reuse { "Nothing".into() } else { gb(p.n("download_bytes")) }),
        ("Space needed", format!("About {} on {} during setup, about 20 GB afterwards", gb(needed(p)), or(p.s("drive"), "F:"))),
        ("Free space", if p.n("free_bytes") > 0.0 { gb(p.n("free_bytes")) } else { "—".into() }),
    ];
    let kind = match p.s("drive_kind") { "nvme" => "NVMe SSD (fast)", "ssd" => "SSD (fast)", "hdd" => "Hard disk (slow)", "usb" => "USB drive (slow)", _ => "" };
    if !kind.is_empty() { facts.push(("Drive", kind.into())); }
    let facts = facts.iter().map(|(name, value)| Grid::new().columns([GridLength::Pixel(150.0), GridLength::STAR]).children((soft(name), strong(value).grid_column(1))).into()).collect();

    let mut page = vec![title("Ready when you are").into(),
        soft(if reuse { "Everything needed is already on this PC, so nothing will be downloaded." } else { "The runtime is downloaded directly from Apple." }).into()];
    page.extend(ui::card(facts));
    if !p.s("storage_notice").is_empty() { page.push(ui::notice(InfoBarSeverity::Warning, p.s("storage_notice"))); }
    if let Some(slow) = slow_drive(p) { page.push(ui::notice(InfoBarSeverity::Warning, &slow)); }
    page.push(small(&format!("Runtime storage: {}", or(p.s("storage_path"), or(p.s("drive"), "Default location")))).into());

    let choose = |name: &str, path: &'static str, failed: &'static str| button(cx, name, move |a, c| pick(a, c, path, failed)).is_enabled(!a.setup.waiting);
    let mut places: Vec<View> = vec![choose("Choose storage location…", "/api/setup/storage", "").into()];
    if p.b("storage_custom") { places.push(choose("Use default location", "/api/setup/storage/reset", "RWSM couldn't change its storage location.").into()); }
    if !reuse {
        places.push(choose("Use an installer I already have…", "/api/setup/installer", "").tooltip(tr("A macOS offline installer RWSM downloaded before, on this PC or another one")));
    }
    places.push(choose("Open an existing runtime…", OPEN_EXISTING, "").tooltip(tr("A macOS runtime made by RWSM before: moved from another PC or drive, or a backup")));
    // Two on a line: with three the longest language doesn't fit.
    let mut places = places.into_iter();
    while let Some(first) = places.next() { page.push(ui::line(8.0, std::iter::once(first).chain(places.next()).collect()).into()); }

    let minutes = if p.n("minutes") > 0.0 { p.n("minutes") } else { 45.0 };
    page.push(soft(&format!("Takes about {minutes} minutes. Keep using your PC meanwhile; keep it plugged in and awake.")).into());
    page.push(ui::column(0.0, vec![
        small("By selecting Install you agree to Apple's").into(),
        HyperlinkButton::new().content(tr("macOS Software License Agreement")).margin(Thickness::xy(-11.0, 0.0)).navigate_uri(LICENSE).expect("a valid address").into(),
        small("RWSM downloads macOS directly from Apple and never redistributes it.").into(),
    ]).into());
    if p.b("emulated") {
        page.push(ui::notice(InfoBarSeverity::Warning, "This PC has an ARM processor. Windows can't run Intel macOS directly on it, so RWSM emulates the processor: setup takes several hours and apps run several times slower than on an Intel or AMD PC."));
    }
    if no_hypervisor(p) {
        page.push(ui::notice(InfoBarSeverity::Error, or(p.s("whpx_problem"), "Windows Hypervisor Platform is not available. Turn it on in Windows Features and restart Windows. If it still does not work, check virtualization in BIOS/UEFI and ensure the Windows hypervisor can start.")));
    }
    if low_space(p) {
        page.push(ui::notice(InfoBarSeverity::Error, &format!("There isn't enough free space on {}: setup needs about {} and {} is free. Free some space or choose another storage location.",
                                                              or(p.s("drive"), "this drive"), gb(needed(p)), gb(p.n("free_bytes")))));
    }
    if !a.setup.error.is_empty() { page.push(ui::notice(InfoBarSeverity::Error, &a.setup.error)); }
    let mut buttons: Vec<View> = vec![accent(cx, "Install", begin).element_ref(&a.focus).is_enabled(!low_space(p) && !no_hypervisor(p) && !a.setup.waiting).into()];
    if no_hypervisor(p) { buttons.push(button(cx, "Check again", |a, c| { a.setup.plan = None; show(a, c, Step::Review); }).into()); }
    buttons.push(button(cx, "Back", |a, c| show(a, c, Step::Runtime)).into());
    page.push(foot(buttons));
    page
}

fn install(a: &App, cx: &Vx) -> Vec<View> {
    let p = &a.setup.progress;
    let failed = p.s("state") == "failed";
    let turning = unknown_length(p);
    let center = |t: TextBlock| t.text_alignment(TextAlignment::Center).horizontal_alignment(HorizontalAlignment::Center);
    let ring = Grid::new().width(184.0).height(184.0).vertical_alignment(VerticalAlignment::Center).children((
        ProgressRing::new().automation_name(tr("Installing the macOS runtime")).width(184.0).height(184.0).is_indeterminate(turning).value(percent(p) as f64),
        ui::column(2.0, vec![
            center(TextBlock::new().text(if turning { "…".into() } else { format!("{}%", percent(p)) }).font_size(32.0).font_weight(FontWeight::SEMI_BOLD)).into(),
            center(small(or(p.s("title"), "Working"))).max_width(130.0).into(),
        ]).vertical_alignment(VerticalAlignment::Center),
    )).into();
    let list = PHASES.iter().zip(phases(p)).map(|((name, _), state)| mark(name, "", state)).collect();
    let mut page = vec![
        title("Installing the macOS runtime").into(), soft("You can close this window. Installation carries on in the background.").into(),
        ui::line(40.0, vec![ring, ui::column(12.0, list).vertical_alignment(VerticalAlignment::Center).into()]).margin(Thickness::xy(0.0, 14.0)).into(),
        soft(p.s("detail")).automation_live_setting(AutomationLiveSetting::Polite).into(),
    ];
    if !a.setup.error.is_empty() { page.push(ui::notice(if a.setup.error.starts_with("Report saved") { InfoBarSeverity::Success } else { InfoBarSeverity::Error }, &a.setup.error)); }
    if failed {
        page.push(foot(vec![
            accent(cx, "Try again", |a, c| {
                a.setup.error.clear();
                a.setup.progress = json!({ "percent": 0 });
                let body = json!({ "runtime": "full", "license_accepted": true, "retry": true }).to_string();
                task(c, move || api::post("/api/setup/begin", &body), |a, c, _| if a.setup.step == Step::Install { poll(a, c) });
            }).element_ref(&a.focus).into(),
            button(cx, "Save diagnostic report", |_, c| task(c, || api::post("/api/diagnostics/export", ""), |a, _, r| {
                a.setup.error = if r.ok() { format!("Report saved to {}", r.s("path")) } else { "Couldn't save the report.".into() };
            })).into(),
        ]));
    }
    page
}

// ---------- clicks ----------
const OPEN_EXISTING: &str = "/api/setup/open-existing";

/// The buttons that change what's reviewed. rwsmd shows the dialog.
fn pick(a: &mut App, cx: &Cx, path: &'static str, failed: &'static str) {
    a.setup.waiting = true;
    task(cx, move || api::post(path, ""), move |a, cx, r| {
        a.setup.waiting = false;
        if a.page != Page::Setup || a.setup.step != Step::Review { return; }
        if !r.ok() { a.setup.error = r.error_or(failed); return; }   // no text: the user closed the dialog
        if path == OPEN_EXISTING { a.go(cx, Page::Library); return; }   // the library starts it like an installed runtime
        a.setup.plan = None;
        show(a, cx, Step::Review);
    });
}

fn begin(a: &mut App, cx: &Cx) {
    a.setup.waiting = true;
    let body = json!({ "runtime": "full", "license_accepted": true }).to_string();
    task(cx, move || api::post("/api/setup/begin", &body), |a, cx, r| {
        a.setup.waiting = false;
        if a.page != Page::Setup || a.setup.step != Step::Review { return; }
        if r.as_ref().is_none_or(|v| v["ok"] == Value::Bool(false) && !v.s("error").is_empty()) { a.setup.error = r.error_or(library::NOT_RESPONDING); return; }
        show(a, cx, Step::Install);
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

fn poll(_: &mut App, cx: &Cx) {
    task(cx, || api::get("/api/setup/progress"), |a, cx, s| {
        if a.page != Page::Setup || a.setup.step != Step::Install { return; }
        let Some(s) = s else { a.after(cx, POLL, 2000, poll); return };
        match s.s("state") {
            "failed" => a.setup.error = or(s.s("error"), "Setup stopped.").into(),
            "ready" => a.after(cx, POLL, 700, |a, c| show(a, c, Step::Done)),
            _ => a.after(cx, POLL, 2000, poll),
        }
        a.setup.progress = s;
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
