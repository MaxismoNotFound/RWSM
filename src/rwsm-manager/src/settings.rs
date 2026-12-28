//! Settings: one page at a time, picked on the left. Each row is a title, a note and its controls.
use rwsm_runtime::api::{self, Json};
use rwsm_runtime::{password, paths};
use crate::i18n::tr;
use crate::library;
use crate::ui::{self, button, small, strong, Tone};
use crate::{on, on_text, on_value, task, App, Cx, Page, Vx};
use serde_json::{json, Value};
use windows_reactor::*;
use windows_sys::Win32::Foundation::FILETIME;

const PAGES: [(&str, &str, &str); 8] = [
    ("General", "How RWSM starts and where your Mac apps show up.", "\u{E713}"),
    ("macOS", "Your Mac, its version and its storage.", "\u{E7F4}"),
    ("Mac mode", "Use macOS as a Mac: its whole desktop in one window.", "\u{E737}"),
    ("Performance", "Memory, processor, screen size and graphics for macOS.", "\u{EC4A}"),
    ("Devices & files", "iPhone, iPad, Bluetooth and your Windows files.", "\u{E8EA}"),
    ("Runtime password", "The password Mac apps ask for.", "\u{E8D7}"),
    ("Updates", "Keep RWSM up to date.", "\u{E895}"),
    ("Help", "Reports and repairs when something doesn't work.", "\u{E897}"),
];

/// The menu's width: the longest language fits.
const PANE: f64 = 296.0;

// Timer keys.
const MACOS27: usize = 100;
const BUILD27: usize = 101;
const UPDATE: usize = 102;
const EVERY_MINUTE: usize = 103;

/// What rwsmd last answered, and what's picked but not applied yet.
#[derive(Default)]
pub struct State {
    page: usize,
    on: [bool; 6],          // SWITCHES
    idle_recommended: bool,
    scale: Value,
    resources: Value,
    memory: String,
    cpus: String,
    display: Value,
    fixed: bool,            // a Mac screen size of its own instead of Windows'
    ratio: String,
    size: String,
    graphics: Value,
    usb: Vec<Value>,
    usb_state: String,
    waiting: Option<&'static str>,   // the button that waits for its answer
    password: Option<String>,        // while it's shown
    form: bool,
    new: String,
    again: String,
    password_message: String,
    password_busy: bool,
    update: Value,
    macos27: Value,
    build: Value,
    asked27: bool,
    switch_error: String,
}

// ---------- the pages ----------
pub fn view(a: &App, cx: &mut Vx) -> View {
    let s = &a.set;
    let items: Vec<KeyedView> = PAGES.iter().enumerate().map(|(i, (name, _, glyph))| {
        keyed(i, NavigationViewItem::new().tag(i.to_string()).icon(Icon::font(*glyph)).content(tr(name)).is_selected(i == s.page))
    }).collect();
    let cards = match s.page {
        0 => vec![general(a, cx)],
        1 => macos(a, cx),
        2 => mac_mode(s, cx),
        3 => vec![performance(s, cx)],
        4 => devices(s, cx),
        5 => vec![password(s, cx)],
        6 => vec![updates(s, cx)],
        _ => vec![ui::card(vec![ui::row(strong("Diagnostic report").into(), vec![small("Collects logs, with your user name and file paths removed.").into()],
            vec![button(cx, "Save", |_, c| task(c, || api::post("/api/diagnostics/export", ""), |a, c, r| {
                if r.ok() { a.toast(c, &format!("Report saved to {}", r.s("path")), Tone::Ok) } else { a.toast(c, "Couldn't save the report.", Tone::Bad) }
            })).into()])])],
    };
    let (name, about, _) = PAGES[s.page];
    let mut parts: Vec<View> = vec![ui::title(name).into(), ui::soft(about).margin(Thickness::new(0.0, 0.0, 0.0, 10.0)).into()];
    parts.extend(cards.into_iter().flatten());
    let body = ScrollViewer::new().automation_name(tr(name)).content(ui::column(8.0, parts).width((a.width - PANE - 80.0).clamp(400.0, 860.0)).horizontal_alignment(HorizontalAlignment::Left).margin(Thickness::new(32.0, 20.0, 32.0, 32.0)));
    let nav = NavigationView::new().pane_display_mode(NavigationViewPaneDisplayMode::Left).open_pane_length(PANE)
        .is_settings_visible(false).is_back_button_visible(NavigationViewBackButtonVisible::Collapsed).is_pane_toggle_button_visible(false)
        .pane_header(strong("Settings").font_size(20.0).margin(Thickness::new(16.0, 12.0, 0.0, 12.0)))
        .pane_footer(small(format!("RWSM {}", s.update.s("current")).trim()).margin(Thickness::new(16.0, 0.0, 0.0, 16.0)))
        .keyed_menu_items(items)
        .on_selected_tag_changed(cx.callback(|tag: Option<std::rc::Rc<str>>| {
            let page = tag.and_then(|t| t.parse().ok());
            crate::Msg::new(move |a, _| if let Some(p) = page { a.set.page = p })
        }))
        // Its own for each page, so a page opens at its top.
        .content(Grid::new().keyed_children([keyed(s.page, body)]));
    Border::new().element_ref(&a.focus).content(nav).into()
}

/// Leaves out the rows there's nothing to say on.
fn card(rows: Vec<Option<View>>) -> Option<View> { ui::card(rows.into_iter().flatten().collect()) }
fn row(name: &str, note: &str, side: Vec<View>) -> Option<View> { Some(ui::row(strong(name).into(), vec![small(note).into()], side)) }

fn general(a: &App, cx: &Vx) -> Option<View> {
    let s = &a.set;
    let auto = s.scale.s("setting") == "auto";
    let end = if auto { format!(" ({}% on this PC).", s.scale.n("scale")) } else { ".".into() };
    let note = if s.scale.is_null() { "How big Mac apps and their text appear. Auto follows Windows.".into() }
        else { format!("How big Mac apps and their text appear. Auto matches Windows' display scaling{end}") };
    let scales: Vec<_> = [("auto", "Auto"), ("100", "100%"), ("125", "125%"), ("150", "150%"), ("175", "175%"), ("200", "200%"), ("250", "250%")]
        .iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
    card(vec![
        row("Start with Windows", "Start RWSM and macOS when you sign in.", vec![switch(s, cx, AUTO_START, "Start with Windows")]),
        row("Start menu folder", "Put Mac apps in a \"RWSM Apps\" folder. Search finds them either way.", vec![switch(s, cx, MENU_FOLDER, "Start menu folder")]),
        row("Free memory when idle", if s.idle_recommended { "Recommended on this PC: shut macOS down 10 minutes after the last Mac app closes, instead of pausing it. Gives its memory back to Windows; the next app takes longer to open." }
            else { "Shut macOS down 10 minutes after the last Mac app closes, instead of pausing it. The next app takes longer to open." }, vec![switch(s, cx, IDLE, "Free memory when idle")]),
        row("Stop when closed", "When you close this window and no Mac app is open, shut macOS down and stop RWSM in the background. The next app takes longer to open.", vec![switch(s, cx, QUIT, "Stop when closed")]),
        row("Mac app size", &note, vec![ui::choose(cx, "Mac app size", &scales, s.scale.s("setting"), set_scale).min_width(120.0).into()]),
        row("Language", "The language of this window.", vec![crate::languages(cx).min_width(180.0).into()]),
    ])
}

fn macos(a: &App, cx: &Vx) -> Vec<Option<View>> {
    let s = &a.set;
    let (tone, state, _) = library::status(&a.lib);
    let last = &s.macos27["last"];
    // "macOS Tahoe 26.7"; macOS 27 has no name in its own files yet, so its number alone.
    let version = match last.s("version") { "" => "macOS".into(), v if v.starts_with("26.") => format!("macOS Tahoe {v}"), v => format!("macOS {v}") };
    let (used, ram) = a.lib.memory;
    let memory = if ram <= 0.0 { "—".into() } else if used > 0.0 { format!("{:.1} GB in use of {:.0} GB", used / 1024.0, ram / 1024.0) }
        else { format!("Up to {:.0} GB while Mac apps are open", ram / 1024.0) };
    let runtime = ui::column(12.0, vec![
        ui::row(ui::line(10.0, vec![ui::dot(tone), strong(&version).into()]).into(), vec![ui::live(&state).into()], vec![
            button(cx, if a.lib.awake() { "Sleep" } else { "Wake" }, |a, c| {
                let path = if a.lib.awake() { "/api/vm/sleep" } else { "/api/vm/start" };
                task(c, move || api::post(path, ""), |a, c, _| library::refresh_runtime(a, c));
            }).into(),
            button(cx, "Shut down", |a, _| shut_down(a)).into(),
        ]),
        small(&memory).into(),
        ProgressBar::new().automation_name(tr("Memory")).value(if ram > 0.0 { (used / ram * 100.0).min(100.0) } else { 0.0 }).into(),
    ]).margin(Thickness::xy(18.0, 16.0));

    vec![Some(ui::panel(runtime)), card(vec![
        a.lib.storage.as_ref().and_then(|d| {
            let kind = match d.s("bus") { "nvme" => " (NVMe SSD)", "usb" => " (USB drive)", _ => "" };
            let note = if d.b("slow") { format!("The runtime is on a hard disk ({}). Mac apps start much faster from an SSD.", d.s("drive")) } else { format!("The runtime is on {}{kind}.", d.s("drive")) };
            row("Storage", &note, vec![button(cx, "Free up space", |_, c| task(c, || api::post("/api/vm/compact", ""), |a, c, r| {
                if r.ok() { a.toast(c, "RWSM will free up space the next time no Mac app is open for a few minutes.", Tone::Ok) }
                else { a.toast(c, "Couldn't schedule that. Try again.", Tone::Bad) }
            })).tooltip(tr("Gives unused space inside macOS back to Windows. Runs the next time no Mac app is open."))])
        }),
        build_view(a, cx),
        switch_view(s, cx),
        apps_view(s, cx),
        remove_view(s, cx),
        row("Repair macOS", "Installs macOS again. Files in your Windows folders are kept.", vec![button(cx, "Repair", |a, c| a.go(c, Page::Setup)).into()]),
    ])]
}

fn mac_mode(s: &State, cx: &Vx) -> Vec<Option<View>> {
    vec![card(vec![
        row("Mac mode", "Show the whole macOS desktop, with its menu bar, Dock and desktop icons, in one window, instead of giving each Mac app its own Windows window.", vec![switch(s, cx, DESKTOP, "Mac mode")]),
        s.on[DESKTOP].then(|| row("Mac desktop", "Brings the Mac desktop window back after you close it. Opening a Mac app does too.", vec![
            button(cx, "Open", |_, c| task(c, || api::post("/api/desktop/open", ""), |a, c, r| if !r.ok() { a.toast(c, &r.error_or("Couldn't open the macOS desktop."), Tone::Bad); })).into(),
        ])).flatten(),
    ]), card(vec![
        row("Fullscreen", "F11 or Alt+Enter switches the Mac desktop between a window and the whole screen.", vec![]),
        row("Closing the window", "Closing it only hides the desktop: your Mac apps keep running, and macOS rests when nothing is open.", vec![]),
        row("Screen size", "Settings > Performance > Mac screen sets the desktop's size. This PC's own screen size fills a monitor without black bars.", vec![]),
    ])]
}

fn performance(s: &State, cx: &Vx) -> Option<View> {
    let named = |name: &str, field: ComboBox| -> View { field.header(small(name)).min_width(150.0).into() };
    let resources = (!s.resources.is_null()).then(|| {
        let r = &s.resources;
        let (mem, cpus) = (r.n("memory_mib") as i64, r.n("cpus") as i64);
        let memory: Vec<_> = choices(&[4096, 5120, 6144, 8192, 10240, 12288, 16384, 20480, 24576, 32768, 49152, 65536], 4096, r.n("max_mib") as i64, mem)
            .into_iter().map(|m| (m.to_string(), memory_label(m))).collect();
        let cores: Vec<_> = choices(&[2, 4, 6, 8, 10, 12, 14, 16], 2, r.n("max_cpus") as i64, cpus).into_iter()
            .map(|c| (c.to_string(), format!("{c}{}", if c == 4 { " (default)" } else { "" }))).collect();
        let changed = s.memory != mem.to_string() || s.cpus != cpus.to_string();
        ui::row(strong("Memory and processor").into(), vec![
            small(&format!("This PC has {:.0} GB of memory and {} logical cores. More memory and cores help large apps such as Xcode; macOS uses them only while it runs.", r.n("host_mib") / 1024.0, r.n("host_cpus"))).into(),
            ui::line(12.0, vec![
                named("Memory", ui::choose(cx, "Memory", &memory, &s.memory, |a, _, v| a.set.memory = v)),
                named("CPU cores", ui::choose(cx, "CPU cores", &cores, &s.cpus, |a, _, v| a.set.cpus = v)),
            ]).into(),
        ], vec![button(cx, "Apply", apply_resources).is_enabled(changed && s.waiting != Some("resources")).into()])
    });
    let display = (!s.display.is_null()).then(|| {
        let d = &s.display;
        let mut under = vec![
            small("Native follows this PC's current screen size. Turn on the override to choose a fixed Mac screen size. Larger sizes use more of the GPU and CPU while apps are open.").into(),
            CheckBox::new().content(tr("Override native screen size")).is_checked(s.fixed).on_is_checked_changed(on_value(cx, |a, _, on: Option<bool>| a.set.fixed = on == Some(true))).into(),
        ];
        if s.fixed {
            let ratios: Vec<_> = DISPLAY_GROUPS.iter().map(|(ratio, label, _)| (ratio.to_string(), label.to_string())).collect();
            let sizes: Vec<_> = sizes(&s.ratio).iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
            under.push(ui::line(12.0, vec![
                named("Aspect ratio", ui::choose(cx, "Aspect ratio", &ratios, &s.ratio, |a, _, v| { a.set.size = size_in(&v, &a.set.size).into(); a.set.ratio = v; })),
                named("Size", ui::choose(cx, "Size", &sizes, &s.size, |a, _, v| a.set.size = v)),
            ]).into());
        }
        let changed = s.fixed == d.b("native_mode") || (s.fixed && s.size != d.s("resolution"));
        ui::row(strong("Mac screen").into(), under, vec![button(cx, "Apply", apply_display).is_enabled(changed && s.waiting != Some("display")).into()])
    });
    let graphics = (!s.graphics.is_null()).then(|| {
        let g = &s.graphics;
        let accelerated = g.s("mode") == "reims-vgpu";
        let mut under = vec![small(&graphics_note(g)).into()];
        if !g.s("hint").is_empty() && (!accelerated || g.n("gpu_lost") > 0.0) { under.push(small(g.s("hint")).into()); }
        let side = if accelerated && g.b("macos27") { vec![] } else {
            vec![button(cx, if accelerated { "Use compatible graphics" } else { "Use GPU acceleration" }, switch_graphics).is_enabled(s.waiting != Some("graphics")).into()]
        };
        ui::row(strong("Graphics").into(), under, side)
    });
    card(vec![resources, display, graphics])
}

fn devices(s: &State, cx: &Vx) -> Vec<Option<View>> {
    let mut usb = vec![row("iPhone, iPad and Bluetooth",
        "An iPhone or iPad connects to macOS by itself, so Finder and Xcode see it. Disconnect gives it back to Windows until you unplug it. A USB Bluetooth adapter (Broadcom) can connect here too.",
        vec![button(cx, "Refresh", refresh_usb).into()])];
    if !s.usb_state.is_empty() { usb.push(Some(ui::live(&s.usb_state).into())); }
    for d in &s.usb {
        let name = usb_name(d);
        let ask = d.clone();
        usb.push(Some(ui::row(ui::text(&name).into(), vec![], vec![
            button(cx, if d.b("attached") { "Disconnect" } else { "Connect" }, move |a, c| connect_usb(a, c, &ask)).is_enabled(s.waiting != Some("usb")).into(),
        ])));
    }
    vec![card(usb), card(vec![row("Windows drives in macOS",
        "Your drives are in Finder under Windows, with Desktop, Documents and Downloads in the sidebar. Drag files from File Explorer onto a Mac app to open them.",
        vec![button(cx, "Show in Finder", |_, c| task(c, || api::post("/api/fs/open", ""), |a, c, r| if r.as_ref().is_none_or(|v| v["ok"] == Value::Bool(false)) {
            a.toast(c, &r.error_or("Couldn't open Finder."), Tone::Bad);
        })).into()])])]
}

fn password(s: &State, cx: &Vx) -> Option<View> {
    let mut under = vec![
        small("Type this when a Mac app asks for your password.").into(),
        ui::line(8.0, vec![
            TextBox::new().automation_name(tr("Runtime password")).is_read_only(true).width(300.0).text(s.password.clone().unwrap_or_else(|| tr("Hidden"))).into(),
            button(cx, if s.password.is_some() { "Hide" } else { "Show" }, |a, c| if a.set.password.take().is_none() { read_password(a, c) }).into(),
            button(cx, "Change", |a, _| a.set.form = !a.set.form).into(),
        ]).into(),
    ];
    if s.form {
        let field = |name: &str, value: &str| PasswordBox::new().header(tr(name)).width(300.0).horizontal_alignment(HorizontalAlignment::Left).password(value);
        under.push(field("New password", &s.new).on_password_changed(on_text(cx, |a, v| a.set.new = v)).into());
        under.push(field("Confirm new password", &s.again).on_password_changed(on_text(cx, |a, v| a.set.again = v)).into());
        under.push(small("8–128 standard printable characters.").into());
        under.push(ui::accent(cx, "Save password", change_password).is_enabled(!s.password_busy)
            .key_accelerators(KeyAccelerators::new([KeyAccelerator::new(AcceleratorKey::Enter, AcceleratorModifiers::None, on(cx, change_password))])).into());
    }
    under.push(ui::live(&s.password_message).into());
    ui::card(vec![ui::row(strong("Runtime password").into(), under, vec![])])
}

fn updates(s: &State, cx: &Vx) -> Option<View> {
    let u = &s.update;
    let (note, action) = update_note(u);
    card(vec![
        Some(ui::row(strong(format!("RWSM {}", u.s("current")).trim()).into(), vec![ui::live(&note).into()],
            vec![button(cx, &action, update).is_enabled(!(u.b("checking") || u.b("installing"))).into()])),
        row("Install updates automatically", "Only while macOS is shut down. macOS, your apps and settings stay.", vec![switch(s, cx, AUTO_UPDATE, "Install updates automatically")]),
    ])
}

// ---------- opening, closing ----------
pub fn opened(a: &mut App, cx: &Cx) {
    for n in [AUTO_START, MENU_FOLDER, IDLE, DESKTOP, QUIT] { refresh_switch(cx, n); }
    refresh_usb(a, cx);
    refresh_resources(cx);
    refresh_display(cx);
    refresh_graphics(cx);
    refresh_update(cx);
    refresh_scale(cx);
}

pub fn closed(a: &mut App) {
    let s = &mut a.set;
    s.password = None;
    s.form = false;
    (s.new, s.again, s.password_message) = Default::default();
}

// ---------- switches ----------
struct Setting { path: &'static str, failed: &'static str, on: &'static str, off: &'static str }
const FAILED: &str = "Couldn't change the setting.";
const SWITCHES: [Setting; 6] = [
    Setting { path: "/api/settings/auto-start", failed: "Couldn't change startup settings.", on: "", off: "" },
    Setting { path: "/api/settings/start-menu-folder", failed: FAILED, on: "Mac apps are moving to the RWSM Apps folder.", off: "Mac apps are moving back next to Windows apps." },
    Setting { path: "/api/settings/desktop-mode", failed: FAILED, on: "macOS now opens as one desktop window.", off: "Mac apps open in their own windows again." },
    Setting { path: "/api/settings/idle-shutdown", failed: FAILED, on: "", off: "" },
    Setting { path: "/api/update/auto", failed: "Couldn't change the update setting.", on: "", off: "" },
    Setting { path: "/api/settings/quit-on-close", failed: FAILED, on: "", off: "" },
];
const AUTO_START: usize = 0;
const MENU_FOLDER: usize = 1;
const DESKTOP: usize = 2;
const IDLE: usize = 3;
const AUTO_UPDATE: usize = 4;
const QUIT: usize = 5;

fn switch(s: &State, cx: &Vx, n: usize, name: &str) -> View {
    ToggleSwitch::new().automation_name(tr(name)).is_on(s.on[n]).on_content(tr("On")).off_content(tr("Off"))
        .on_toggled(on_value(cx, move |a, c, on| flip(a, c, n, on))).into()
}

/// What the service then says is what the switch shows.
fn flip(a: &mut App, cx: &Cx, n: usize, on: bool) {
    a.set.on[n] = on;
    let s = &SWITCHES[n];
    task(cx, move || api::post(s.path, if on { "on" } else { "off" }), move |a, cx, r| {
        if !r.ok() { a.toast(cx, s.failed, Tone::Bad); }
        else if !s.on.is_empty() { a.toast(cx, if on { s.on } else { s.off }, Tone::Faint); }
        if n == AUTO_UPDATE { refresh_update(cx); } else { refresh_switch(cx, n); }
    });
}

fn refresh_switch(cx: &Cx, n: usize) {
    task(cx, move || api::get(SWITCHES[n].path), move |a, cx, r| {
        if r.is_none() {
            if n == AUTO_START { a.toast(cx, "Couldn't read startup settings.", Tone::Bad); }
            return;
        }
        a.set.on[n] = r.b("enabled");
        if n == IDLE { a.set.idle_recommended = !r.b("enabled") && r.n("host_mib") > 0.0 && r.n("host_mib") <= 8192.0; }
    });
}

fn refresh_scale(cx: &Cx) { task(cx, || api::get("/api/settings/ui-scale"), |a, _, r| if let Some(r) = r { a.set.scale = r; }); }

fn set_scale(a: &mut App, cx: &Cx, want: String) {
    a.set.scale["setting"] = json!(want);
    task(cx, move || api::post("/api/settings/ui-scale", &want), |a, cx, r| {
        if !r.ok() { a.toast(cx, "Couldn't change the size.", Tone::Bad); }
        refresh_scale(cx);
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

fn refresh_resources(cx: &Cx) {
    task(cx, || api::get("/api/settings/resources"), |a, _, r| {
        let Some(r) = r else { return };
        (a.set.memory, a.set.cpus) = ((r.n("memory_mib") as i64).to_string(), (r.n("cpus") as i64).to_string());
        a.set.resources = if r.n("cpus") > 0.0 { r } else { Value::Null };
    });
}

fn apply_resources(a: &mut App, cx: &Cx) {
    a.set.waiting = Some("resources");
    let want = format!("{} {}", a.set.cpus, a.set.memory);
    task(cx, move || api::post("/api/settings/resources", &want), |a, cx, r| {
        a.set.waiting = None;
        refresh_resources(cx);
        saved(a, cx, r, "Couldn't change the runtime's resources.", "resources");
    });
}

/// After a change that macOS only takes over when it starts.
fn saved(a: &mut App, cx: &Cx, r: Option<Value>, failed: &str, what: &'static str) {
    if !r.ok() { a.toast(cx, &r.error_or(failed), Tone::Bad); return; }
    if !r.b("restart_needed") { a.toast(cx, "Saved.", Tone::Faint); return; }
    a.toast(cx, &format!("Saved. The new {what} {} the next time macOS starts.", if what.ends_with('s') { "apply" } else { "applies" }), Tone::Faint);
    a.ask(format!("Restart macOS now to use the new {what}?\n\nOpen Mac apps will close."), move |_, c| {
        task(c, || if api::post("/api/vm/stop", "").ok() { api::post("/api/vm/start", ""); }, move |a, c, _| {
            library::refresh_runtime(a, c);
            a.toast(c, &format!("macOS is restarting with the new {what}."), Tone::Faint);
        });
    });
}

// ---------- the Mac's screen size ----------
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

fn sizes(ratio: &str) -> &'static [(&'static str, &'static str)] { DISPLAY_GROUPS.iter().find(|g| g.0 == ratio).unwrap_or(&DISPLAY_GROUPS[0]).2 }

/// The size to pick in this ratio: the one picked before, if it has it.
fn size_in(ratio: &str, preferred: &str) -> &'static str {
    let all = sizes(ratio);
    all.iter().find(|s| s.0 == preferred).unwrap_or(&all[0]).0
}

fn refresh_display(cx: &Cx) {
    task(cx, || api::get("/api/settings/display"), |a, _, d| {
        let Some(d) = d else { return };
        let s = &mut a.set;
        if d.s("resolution").is_empty() { s.display = Value::Null; return; }
        s.fixed = !d.b("native_mode");
        let current = if !s.fixed && d.n("host_width") > 0.0 { format!("{}x{}", d.n("host_width"), d.n("host_height")) } else { d.s("resolution").to_string() };
        s.ratio = ratio_of(&current).or_else(|| ratio_of(d.s("resolution"))).unwrap_or("16:9").into();
        s.size = size_in(&s.ratio, &current).into();
        s.display = d;
    });
}

fn apply_display(a: &mut App, cx: &Cx) {
    a.set.waiting = Some("display");
    let want = if a.set.fixed { a.set.size.clone() } else { "native".into() };
    task(cx, move || api::post("/api/settings/display", &want), |a, cx, r| {
        a.set.waiting = None;
        refresh_display(cx);
        saved(a, cx, r, "Couldn't change the Mac screen size.", "screen size");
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
            note += " The GPU stopped drawing today and RWSM restarted macOS";
            note += if on27 || lost > 1.0 { "." } else { "; if it happens again, RWSM switches to compatible graphics." };
        }
        return note;
    }
    let why = match g["fallback"].s("reason") {
        "device-lost" => " RWSM switched to them because the GPU stopped drawing twice.",
        "below-floor" => " RWSM switched to them because this GPU lacks Vulkan features RWSM's GPU acceleration needs.",
        _ => "",
    };
    format!("Compatible graphics: every app shows, but without GPU acceleration (slower, no 3D or WebGL).{why}")
}

fn refresh_graphics(cx: &Cx) {
    task(cx, || api::get("/api/settings/graphics"), |a, _, g| if let Some(g) = g { a.set.graphics = if g.b("installed") { g } else { Value::Null }; });
}

fn switch_graphics(a: &mut App, _: &Cx) {
    let compatible = a.set.graphics.s("mode") == "reims-vgpu";
    a.ask(if compatible { "Switch to compatible graphics?\n\nmacOS restarts and open Mac apps close. Apps draw without the GPU: slower, and 3D, maps and WebGL may not show." }
          else { "Turn GPU acceleration back on?\n\nmacOS restarts and open Mac apps close." }, move |a, c| {
        a.set.waiting = Some("graphics");
        let body = json!({ "mode": if compatible { "vmware-svga" } else { "reims-vgpu" } }).to_string();
        task(c, move || api::post("/api/settings/graphics", &body), move |a, c, r| {
            a.set.waiting = None;
            if !r.ok() { a.toast(c, &r.error_or("Couldn't change the graphics."), Tone::Bad); }
            else { a.toast(c, if compatible { "Compatible graphics are on." } else { "GPU acceleration is on." }, Tone::Faint); }
            refresh_graphics(c);
            library::refresh_runtime(a, c);
        });
    });
}

// ---------- USB ----------
fn usb_name(d: &Value) -> String {
    let hex = |key: &str| format!("{:04x}", d[key].as_u64().unwrap_or(0x05ac));
    let kind = if d.s("kind") == "bluetooth" { "Bluetooth adapter" } else if d.b("auto") { "iPhone or iPad" } else { "Apple device" };
    format!("{kind} · {}:{}{}", hex("vendor"), hex("product"), if d.b("attached") { " · in macOS" } else { "" })
}

fn refresh_usb(a: &mut App, cx: &Cx) {
    a.set.usb_state = "Looking for Apple USB devices…".into();
    task(cx, || api::get("/api/usb/devices"), |a, _, r| {
        let s = &mut a.set;
        s.waiting = s.waiting.filter(|w| *w != "usb");
        s.usb = r.as_ref().filter(|v| v.ok()).and_then(|v| v["devices"].as_array().cloned()).unwrap_or_default();
        s.usb_state = if r.is_none() { "Couldn't list USB devices.".into() }
            else if !r.ok() { r.error_or("USB support is unavailable.") }
            else if s.usb.is_empty() { "No iPhone, iPad or USB Bluetooth adapter found.".into() } else { String::new() };
    });
}

fn connect_usb(a: &mut App, cx: &Cx, d: &Value) {
    a.set.waiting = Some("usb");
    let path = if d.b("attached") { "/api/usb/detach" } else { "/api/usb/attach" };
    let body = format!("{} {} {} {}", d["bus"], d["address"], d["product"], d["vendor"].as_u64().unwrap_or(1452));
    task(cx, move || api::post(path, &body), |a, cx, r| {
        if !r.ok() { a.toast(cx, &r.error_or("Couldn't change USB connection."), Tone::Bad); }
        refresh_usb(a, cx);
    });
}

// ---------- the runtime password ----------
// Read and changed here, never over the HTTP API.
fn read_password(a: &mut App, cx: &Cx) {
    if a.set.password_busy { a.set.password_message = "A password change is in progress.".into(); return; }
    let pending = password::pending(paths::root());
    a.set.password_busy = pending;
    task(cx, move || {
        if !pending { return password::read(paths::root()); }
        // An earlier change was interrupted: ask macOS which password it took.
        api::post("/api/vm/start", "");
        password::reconcile(paths::root()).and_then(|_| password::read(paths::root()))
    }, move |a, _, r| {
        if pending { a.set.password_busy = false; }
        if a.page != Page::Settings { return; }
        match r {
            Ok(password) => { a.set.password = Some(password); a.set.password_message.clear(); }
            Err(e) => a.set.password_message = if e.is_empty() { "Password is unavailable.".into() } else { e },
        }
    });
}

fn password_problem(new: &str, again: &str) -> Option<&'static str> {
    if new != again { return Some("Passwords do not match."); }
    let fits = (8..=128).contains(&new.len()) && new.bytes().all(|b| (0x20..=0x7e).contains(&b));
    (!fits).then_some("Use 8–128 standard printable characters.")
}

fn change_password(a: &mut App, cx: &Cx) {
    let s = &mut a.set;
    if let Some(problem) = password_problem(&s.new, &s.again) { s.password_message = problem.into(); return; }
    if std::mem::replace(&mut s.password_busy, true) { s.password_message = "A password change is already in progress.".into(); return; }
    s.password_message = "Changing password…".into();
    let new = s.new.clone();
    task(cx, move || {
        api::post("/api/vm/start", "");   // the change needs macOS running
        password::change(paths::root(), &new)
    }, |a, _, r| {
        a.set.password_busy = false;
        match r {
            Ok(_) => { closed(a); a.set.password_message = "Password updated.".into(); }
            Err(e) => a.set.password_message = if e.is_empty() { "Password could not be changed.".into() } else { e },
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

/// What the update row says, and its button.
fn update_note(u: &Value) -> (String, String) {
    let latest = u.s("latest");
    if u.b("installing") { (format!("Installing RWSM {latest}… RWSM closes and opens again."), "Updating".into()) }
    else if u.b("checking") { ("Checking for updates…".into(), "Checking".into()) }
    else if u.b("available") { (format!("RWSM {latest} is available."), format!("Update to {latest}")) }
    else if !u.s("error").is_empty() { (u.s("error").into(), "Check now".into()) }
    else if u.n("checked_at") > 0.0 { (format!("Up to date. Last checked {}.", local_time(u.n("checked_at") as i64)), "Check now".into()) }
    else { ("Checks for updates once a day.".into(), "Check now".into()) }
}

fn refresh_update(cx: &Cx) {
    task(cx, || api::get("/api/update/status"), |a, cx, u| {
        let Some(u) = u else { return };
        a.set.on[AUTO_UPDATE] = u.b("automatic");
        if u.b("checking") && a.page == Page::Settings { a.after(cx, UPDATE, 1500, |_, c| refresh_update(c)); } else { a.cancel(UPDATE); }
        a.set.update = u;
    });
}

fn update(a: &mut App, cx: &Cx) {
    if !a.set.update.b("available") { task(cx, || api::post("/api/update/check", ""), |_, c, _| refresh_update(c)); return; }
    a.ask(format!("Install RWSM {} now?\n\nmacOS shuts down and RWSM closes during the update. Save your work in Mac apps first.", a.set.update.s("latest")), |_, c| install_update(c));
}

fn install_update(cx: &Cx) {
    task(cx, || api::post("/api/update/install", ""), |a, c, r| {
        if !r.ok() { a.toast(c, &r.error_or("The update couldn't be started."), Tone::Bad); }
        else { a.toast(c, "Installing the update. RWSM opens again when it's done.", Tone::Faint); }
        refresh_update(c);
    });
}

// ---------- the offer when the window opens ----------
/// Asks GitHub through rwsmd and waits for it; a newer release that wasn't skipped is offered.
pub fn check_at_start(cx: &Cx) {
    task(cx, || {
        if !api::post("/api/update/check", "").ok() { return None; }
        for _ in 0..90 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let u = api::get("/api/update/status")?;
            if !u.b("checking") { return Some(u); }
        }
        None
    }, |a, _, u| a.offer = u.filter(offered));
}

fn offered(u: &Value) -> bool { u.b("available") && !u.b("skipped") && !u.b("installing") }

/// Install, Skip this version, or Ignore (which asks again next time, as does Escape).
pub fn offer_dialog(u: &Value, cx: &Vx) -> ContentDialog {
    let notes = match u.s("notes") { "" => tr("No patch notes were published for this version."), n => n.to_string() };
    // The notes are GitHub's text, so they aren't translated. shortcut: their Markdown shows as written.
    let notes = ScrollViewer::new().max_height(260.0).content(TextBlock::new().text(notes).text_wrapping(TextWrapping::Wrap));
    let body = ui::column(12.0, vec![
        strong(&format!("RWSM {} → {}", u.s("current"), u.s("latest"))).into(),
        ui::soft("macOS shuts down and RWSM closes during the update. Save your work in Mac apps first.").into(),
        strong("What's new").into(),
        notes.into(),
    ]);
    ContentDialog::new().title(tr("A new version of RWSM is available")).content(body).is_open(true)
        .primary_button_text(tr("Install")).secondary_button_text(tr("Skip this version")).close_button_text(tr("Ignore for now"))
        .default_button(ContentDialogButton::Primary)
        .on_closed(on_value(cx, |a, c, r| {
            let Some(u) = a.offer.take() else { return };
            match r {
                ContentDialogResult::Primary => install_update(c),
                ContentDialogResult::Secondary => {
                    let version = u.s("latest").to_string();
                    task(c, move || api::post("/api/update/skip", &version), |a, c, r| {
                        if !r.ok() { a.toast(c, "Couldn't change the update setting.", Tone::Bad); }
                    });
                }
                _ => {}
            }
        }))
}

pub fn shut_down(a: &mut App) {
    a.ask("Shut down macOS?\n\nOpen Mac apps will close.", |_, c| task(c, || api::post("/api/vm/stop", ""), |a, c, r| {
        if !r.ok() { a.toast(c, &r.error_or("Couldn't shut down the runtime."), Tone::Bad); }
        library::refresh_runtime(a, c);
    }));
}

pub fn start_runtime(cx: &Cx) { task(cx, || api::post("/api/vm/start", ""), |a, c, _| library::refresh_runtime(a, c)); }

// ---------- macOS 27 ----------
// macOS 27 is built from the macOS 26 it was installed over, which stays on the disk.

pub fn start(a: &mut App, cx: &Cx) {
    fn every_minute(a: &mut App, cx: &Cx) {
        a.after(cx, EVERY_MINUTE, 60_000, |a, cx| {
            if a.page == Page::Setup { return; }
            check_build(a, cx);
            if can_remove(&a.set.macos27) || !a.set.asked27 { check_27(a, cx); }
            every_minute(a, cx);
        });
    }
    a.set.asked27 = false;
    a.after(cx, MACOS27, 3000, check_27);
    a.after(cx, BUILD27, 4000, check_build);
    every_minute(a, cx);
}

fn gb(mb: f64) -> String { format!("{:.0} GB", mb / 1024.0) }

fn removing(s: &Value) -> bool { s.b("busy") && s.s("phase") == "removing" }
fn can_remove(s: &Value) -> bool {
    let last = &s["last"];
    removing(s) || last.b("macos27") && (s.b("busy") || last.b("removed") || last.b("has26"))
}

/// Whether macOS 26 can be deleted. rwsmd asks macOS once (a dry run) and keeps the answer.
fn check_27(a: &mut App, cx: &Cx) {
    if a.page == Page::Setup { return; }
    task(cx, || api::get("/api/macos27/status"), |a, cx, s| {
        let Some(s) = s else { return };
        if s.b("busy") { a.after(cx, MACOS27, 5000, check_27); }
        else if s["last"].is_null() && !a.set.asked27 && a.lib.runtime == "ready" {
            a.set.asked27 = true;
            task(cx, || api::post("/api/macos27/check", ""), |a, c, _| a.after(c, MACOS27, 5000, check_27));
        }
        a.set.macos27 = s;
    });
}

fn remove_note(s: &Value) -> String {
    let last = &s["last"];
    if removing(s) { return "Removing macOS 26… This takes a few minutes.".into(); }
    let frees = last.n("frees_mb");
    let mut note = if last.b("removed") {
        format!("Removed. RWSM gives the {} back to Windows the next time no Mac app is open.", gb(frees))
    } else {
        format!("macOS 27 was built from macOS 26, which is still on the disk{}{}",
                if frees > 0.0 { format!(" and takes {}.", gb(frees)) } else { ".".into() },
                if last.b("recovery_file") { "" } else { " It stays: this runtime can't start Recovery without it." })
    };
    if !last.s("error").is_empty() { note += &format!(" ({})", last.s("error")); }
    note
}

fn remove_view(s: &State, cx: &Vx) -> Option<View> {
    if !can_remove(&s.macos27) { return None; }
    let last = &s.macos27["last"];
    let go = button(cx, "Remove macOS 26", remove_26).is_enabled(last.b("recovery_file") && !s.macos27.b("busy")).tooltip(tr("Deletes macOS 26, which macOS 27 was built from. Recovery stays."));
    row("macOS 26", &remove_note(&s.macos27), if last.b("removed") { vec![] } else { vec![go] })
}

fn remove_26(a: &mut App, _: &Cx) {
    a.ask("Remove macOS 26?\n\nFiles you kept in macOS 26 are deleted, and you can't go back to macOS 26 again without reinstalling. macOS 27, its apps and files stay, and so does Recovery.", |_, c| {
        task(c, || api::post("/api/macos27/remove-26", &json!({ "confirm": true }).to_string()), |a, c, r| {
            if !r.ok() { a.toast(c, &r.error_or("Couldn't start removing macOS 26."), Tone::Bad); return; }
            a.toast(c, "Removing macOS 26…", Tone::Ok);
            a.after(c, MACOS27, 1000, check_27);
        });
    });
}

/// Building macOS 27, on a macOS 26 runtime with GPU graphics: hours, with restarts. The step
/// reached survives a restart of RWSM or Windows.
struct BuildRow { shown: bool, action: Option<&'static str>, note: String, again: u32 }

fn build_row(b: &Value, last: &Value, runtime: &str) -> BuildRow {
    let r = |shown, action, note: String, again| BuildRow { shown, action, note, again };
    if b.b("busy") && !b.s("job").is_empty() && b.s("job") != "build" { return r(false, None, String::new(), 5000); }
    if b.b("busy") || b.s("state") == "running" {
        let detail = if b.s("detail").is_empty() { String::new() } else { format!(" ({})", b.s("detail")) };
        return r(true, None, format!("Building macOS 27, step {} of {}: {}…{detail} You can close this window; RWSM carries on.",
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

fn build_view(a: &App, cx: &Vx) -> Option<View> {
    if a.set.build.is_null() { return None; }
    let r = build_row(&a.set.build, &a.set.macos27["last"], &a.lib.runtime);
    if !r.shown { return None; }
    let side = r.action.map(|name| button(cx, name, build_27).tooltip(tr("Builds macOS 27 next to this macOS 26. Takes hours; macOS restarts a few times.")));
    Some(ui::row(strong("macOS 27 · Experimental").into(), vec![
        small(&r.note).into(), small("Uses Liberator, free for noncommercial use.").into(),
        ui::link(cx, "Read its license", |_, c| task(c, || api::post("/api/macos27/license", ""), |_, _, _| {})).into(),
    ], side.into_iter().collect()))
}

fn check_build(a: &mut App, cx: &Cx) {
    if a.page == Page::Setup { return; }
    task(cx, || Some((api::get("/api/macos27/build")?, api::get("/api/macos27/status")?)), |a, cx, r| {
        let Some((b, s)) = r else { return };
        let again = build_row(&b, &s["last"], &a.lib.runtime).again;
        if again > 0 { a.after(cx, BUILD27, again as u64, check_build); }
        let error = if b.b("busy") { "" } else { b.s("job_error") }.to_string();
        if !error.is_empty() && error != a.set.switch_error { a.toast(cx, &error, Tone::Bad); }
        a.set.switch_error = error;
        (a.set.build, a.set.macos27) = (b, s);
    });
}

fn build_27(a: &mut App, _: &Cx) {
    a.ask("Build macOS 27?\n\nRWSM downloads Apple's macOS 27.2 (27 GB) and Liberator inside macOS 26 and builds macOS 27 next to it. It takes a few hours; macOS restarts a few times and Mac apps are slow meanwhile. macOS 27 needs GPU acceleration.\n\nmacOS 26 and its files stay. If the build stops, macOS 26 keeps working.", |a, _| {
        a.ask("Do you accept Liberator's license?\n\nLiberator is made by nullmoth and is free for noncommercial use only (PolyForm Noncommercial License 1.0.0). RWSM downloads it from its official release and checks it.", |_, c| {
            begin_27(c, "/api/macos27/build", json!({ "confirm": true, "license": true }).to_string(), "Building macOS 27…", "Couldn't start building macOS 27.");
        });
    });
}

fn begin_27(cx: &Cx, path: &'static str, body: String, started: &'static str, failed: &'static str) {
    task(cx, move || api::post(path, &body), move |a, cx, r| {
        if !r.ok() { a.toast(cx, &r.error_or(failed), Tone::Bad); return; }
        a.toast(cx, started, Tone::Ok);
        a.after(cx, BUILD27, 1000, check_build);
    });
}

/// macOS 26 and 27 share the disk: Settings changes which one starts, and RWSM checks that it did.
/// Apps of 26 are copied into 27 once by themselves; the button does it again.
fn switch_note(b: &Value, last: &Value, switching: bool) -> String {
    let or = |s: &str, other: &str| if s.is_empty() { other.to_string() } else { s.to_string() };
    let mut note = if switching { format!("{}… This takes a few minutes.", or(b.s("detail"), "Starting macOS")) }
        else if b.b("on26") { "This Mac runs macOS 26 again. macOS 27, its apps and files are still on the disk.".into() }
        else if b.b("can_go_26") { "Faster, and the one to use for Xcode. macOS 27, its apps and files stay, so you can switch again.".into() }
        else if last.b("has26") { "macOS 26 is on the disk, but this runtime was made before RWSM kept its start-up files, so RWSM can't start it.".into() }
        else { "macOS 26 was removed from this runtime. Going back needs a new installation of macOS 26.".to_string() };
    if !b.s("job_error").is_empty() && !b.b("busy") { note += &format!(" ({})", b.s("job_error")); }
    note
}

fn apps_note(b: &Value, copying: bool) -> String {
    let a = &b["apps"];
    if copying { return format!("Bringing your apps from macOS 26{}…", if b.s("detail").is_empty() { String::new() } else { format!(": {}", b.s("detail")) }); }
    if a.is_null() { return "RWSM copies the apps you had in macOS 26, with their settings, once macOS 27 has started.".into(); }
    if !a.s("error").is_empty() { return format!("The apps couldn't be copied: {}", a.s("error")); }
    let (n, no_room, failed) = (a.n("brought"), a.s("no_room"), a.s("failed"));
    if n == 0.0 && no_room.is_empty() && failed.is_empty() { return "macOS 27 has all the apps you had in macOS 26.".into(); }
    let mut note = format!("{} copied into macOS 27. You may have to sign in to them again.", if n == 1.0 { "1 app was".into() } else { format!("{n} apps were") });
    if !no_room.is_empty() { note += &format!(" Not enough space for: {no_room}."); }
    if !failed.is_empty() { note += &format!(" Couldn't be copied: {failed}."); }
    note
}

fn on_27(b: &Value, last: &Value) -> bool { last.b("macos27") && !b.b("on26") }

fn switch_view(s: &State, cx: &Vx) -> Option<View> {
    let (b, last) = (&s.build, &s.macos27["last"]);
    let switching = b.b("busy") && ["to26", "to27"].contains(&b.s("job"));
    let to26 = if switching { b.s("job") == "to26" } else { !b.b("on26") };
    let can = b.b("on26") || b.b("can_go_26");
    if b.is_null() || !(switching || can || on_27(b, last)) { return None; }
    let go = button(cx, if to26 { "Go back to 26" } else { "Switch to 27" }, move |a, _| switch_macos(a, to26)).is_enabled(!b.b("busy")).into();
    row(if to26 { "Go back to macOS 26" } else { "Switch to macOS 27" }, &switch_note(b, last, switching), if !switching && can { vec![go] } else { vec![] })
}

fn apps_view(s: &State, cx: &Vx) -> Option<View> {
    let (b, last) = (&s.build, &s.macos27["last"]);
    let copying = b.b("busy") && b.s("job") == "apps";
    if b.is_null() || !(copying || on_27(b, last) && last.b("has26")) { return None; }
    let go = button(cx, "Bring apps", |_, c| begin_27(c, "/api/macos27/apps", String::new(), "Bringing your apps from macOS 26…", "Couldn't start copying the apps."))
        .is_enabled(!b.b("busy")).tooltip(tr("Copies the apps macOS 27 doesn't have yet from macOS 26, with their settings."));
    row("Apps from macOS 26", &apps_note(b, copying), if copying { vec![] } else { vec![go] })
}

fn switch_macos(a: &mut App, to26: bool) {
    a.ask(if to26 { "Go back to macOS 26?\n\nmacOS restarts, so save your work in Mac apps first. Your macOS 26 is as you left it: apps and files you added in macOS 27 stay in macOS 27. Nothing is deleted, and you can switch again here.\n\nIf macOS 26 doesn't start, RWSM goes back to macOS 27 by itself." }
          else { "Switch to macOS 27?\n\nmacOS restarts, so save your work in Mac apps first. Nothing is deleted, and you can go back here." }, move |_, c| {
        begin_27(c, "/api/macos27/switch", json!({ "confirm": true, "to": if to26 { "26" } else { "27" } }).to_string(),
                 if to26 { "Switching to macOS 26…" } else { "Switching to macOS 27…" }, "Couldn't switch macOS.");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_a_new_release_that_was_not_skipped() {
        assert!(offered(&json!({ "available": true })));
        assert!(!offered(&json!({ "available": true, "skipped": true })));
        assert!(!offered(&json!({ "available": true, "installing": true })));
        assert!(!offered(&json!({ "available": false })));
    }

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
        assert!(apps_note(&json!({ "apps": null }), false).starts_with("RWSM copies"));
        assert!(switch_note(&json!({ "job_error": "E" }), &json!({ "has26": true }), false).ends_with("(E)"));
    }

    #[test]
    fn graphics_say_why() {
        assert!(graphics_note(&json!({ "mode": "reims-vgpu", "gpu": "G", "gpu_lost": 1 })).ends_with("switches to compatible graphics."));
        assert!(graphics_note(&json!({ "mode": "vmware-svga", "fallback": { "reason": "device-lost" } })).ends_with("twice."));
    }
}
