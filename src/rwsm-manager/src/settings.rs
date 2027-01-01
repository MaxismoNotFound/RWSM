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

const PAGES: [(&str, &str, &str); 5] = [
    ("General", "How RWSM starts and where your Mac apps show up.", "\u{E713}"),
    ("macOS", "Your Mac: its appearance, performance, password and storage.", "\u{E7F4}"),
    ("Devices & files", "iPhone, iPad, Bluetooth and your Windows files.", "\u{E8EA}"),
    ("Updates", "Keep RWSM up to date.", "\u{E895}"),
    ("Help", "Reports and repairs when something doesn't work.", "\u{E897}"),
];

/// The menu's width: the longest language fits.
const PANE: f64 = 296.0;

// Timer keys.
const UPDATE: usize = 102;
const LOOK: usize = 103;

/// What rwsmd last answered, and what's picked but not applied yet.
#[derive(Default)]
pub struct State {
    page: usize,
    on: [bool; 6],          // SWITCHES
    idle_recommended: bool,
    scale: Value,
    shortcuts: Value,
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
    look: Value,            // what macOS has chosen in its appearance settings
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
        2 => devices(s, cx),
        3 => vec![updates(s, cx)],
        _ => help(a, cx),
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
        row("Desktop shortcuts", "Whether a Mac app you install also gets a shortcut on your desktop. It is always in the Start menu.", vec![ui::choose(cx, "Desktop shortcuts",
            &[("ask", "Ask"), ("always", "Always"), ("never", "Never")].map(|(v, l)| (v.to_string(), l.to_string())), s.shortcuts.s("setting"), set_shortcuts).min_width(120.0).into()]),
        row("Mac app size", &note, vec![ui::choose(cx, "Mac app size", &scales, s.scale.s("setting"), set_scale).min_width(120.0).into()]),
        row("Language", "The language of this window.", vec![crate::languages(cx).min_width(180.0).into()]),
    ])
}

fn macos(a: &App, cx: &Vx) -> Vec<Option<View>> {
    let s = &a.set;
    let (tone, state, _) = library::status(&a.lib);
    let version = match a.lib.macos.as_str() { "" => "macOS".into(), v if v.starts_with("26.") => format!("macOS Tahoe {v}"), v => format!("macOS {v}") };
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

    let mut page = vec![Some(ui::panel(runtime)), heading("Appearance"), appearance(a, cx), heading("Mac mode"), mac_mode(s, cx),
        heading("Performance"), performance(s, cx), heading("Password and storage"), password(s, cx)];
    page.push(card(vec![
        a.lib.storage.as_ref().and_then(|d| {
            let kind = match d.s("bus") { "nvme" => " (NVMe SSD)", "usb" => " (USB drive)", _ => "" };
            let note = if d.b("slow") { format!("The runtime is on a hard disk ({}). Mac apps start much faster from an SSD.", d.s("drive")) } else { format!("The runtime is on {}{kind}.", d.s("drive")) };
            row("Storage", &note, vec![button(cx, "Free up space", |_, c| task(c, || api::post("/api/vm/compact", ""), |a, c, r| {
                if r.ok() { a.toast(c, "RWSM will free up space the next time no Mac app is open for a few minutes.", Tone::Ok) }
                else { a.toast(c, "Couldn't schedule that. Try again.", Tone::Bad) }
            })).tooltip(tr("Gives unused space inside macOS back to Windows. Runs the next time no Mac app is open."))])
        }),
        row("Repair macOS", "Installs macOS again. Files in your Windows folders are kept.", vec![button(cx, "Repair", |a, c| a.go(c, Page::Setup)).into()]),
    ]));
    page
}

fn heading(name: &str) -> Option<View> {
    Some(strong(name).font_size(16.0).automation_heading_level(AutomationHeadingLevel::Level2).margin(Thickness::new(0.0, 14.0, 0.0, 0.0)).into())
}

fn mac_mode(s: &State, cx: &Vx) -> Option<View> {
    let on = s.on[DESKTOP];
    card(vec![
        row("Mac mode", "Show the whole macOS desktop, with its menu bar, Dock and desktop icons, in one window, instead of giving each Mac app its own Windows window.", vec![switch(s, cx, DESKTOP, "Mac mode")]),
        on.then(|| row("Mac desktop", "Brings the Mac desktop window back after you close it. Opening a Mac app does too.", vec![
            button(cx, "Open", |_, c| task(c, || api::post("/api/desktop/open", ""), |a, c, r| if !r.ok() { a.toast(c, &r.error_or("Couldn't open the macOS desktop."), Tone::Bad); })).into(),
        ])).flatten(),
        on.then(|| row("Fullscreen", "F11 or Alt+Enter switches the Mac desktop between a window and the whole screen.", vec![])).flatten(),
        on.then(|| row("Closing the window", "Closing it only hides the desktop: your Mac apps keep running, and macOS rests when nothing is open.", vec![])).flatten(),
    ])
}

// ---------- appearance, as macOS' own System Settings has it ----------
const ACCENTS: [(&str, &str, (u8, u8, u8)); 9] = [
    ("multicolor", "Multicolor", (0, 0, 0)), ("4", "Blue", (0, 122, 255)), ("5", "Purple", (149, 61, 150)), ("6", "Pink", (247, 79, 158)),
    ("0", "Red", (255, 82, 87)), ("1", "Orange", (247, 130, 27)), ("2", "Yellow", (255, 198, 0)), ("3", "Green", (98, 186, 70)), ("-1", "Graphite", (140, 140, 140)),
];

const LIGHT: Color = Color::rgb(236, 236, 240);
const DARK: Color = Color::rgb(44, 44, 48);

/// A small picture of a Mac window on a desktop.
fn thumbnail(desk: Color, window: Color) -> View {
    let window = Border::new().width(40.0).height(26.0).corner_radius(4.0).background(window).margin(Thickness::new(16.0, 12.0, 0.0, 0.0));
    Border::new().width(64.0).height(42.0).corner_radius(6.0).background(desk).content(window).into()
}

fn appearance_picture(value: &str) -> View {
    let (blue, white, black) = (Color::rgb(64, 140, 230), Color::rgb(255, 255, 255), Color::rgb(30, 30, 32));
    match value {
        "light" => thumbnail(LIGHT, white),
        "dark" => thumbnail(DARK, black),
        "clear" => thumbnail(blue, Color::argb(70, 255, 255, 255)),
        "tinted" => thumbnail(blue, Color::argb(190, 255, 255, 255)),
        // Auto: half of each.
        _ => Grid::new().width(64.0).height(42.0).columns([GridLength::STAR, GridLength::STAR]).children((
            Border::new().background(LIGHT).corner_radius(CornerRadius::new(6.0, 0.0, 0.0, 6.0)),
            Border::new().background(DARK).corner_radius(CornerRadius::new(0.0, 6.0, 6.0, 0.0)).grid_column(1),
        )).into(),
    }
}

/// One choice among pictures.
fn tiles(cx: &Vx, key: &'static str, all: &[(&'static str, &str)], now: &str) -> View {
    ui::line(20.0, all.iter().map(|&(value, label)| {
        let picture = ui::column(6.0, vec![appearance_picture(value), small(label).horizontal_alignment(HorizontalAlignment::Center).into()]);
        RadioButton::new().group_name(key).automation_name(tr(label)).is_checked(value == now).content(picture)
            .on_checked(on_value(cx, move |a, c, _: Option<bool>| change(a, c, key, value.to_string()))).into()
    }).collect()).into()
}

fn dot(color: (u8, u8, u8)) -> Border { Border::new().width(18.0).height(18.0).corner_radius(9.0).background(Color::rgb(color.0, color.1, color.2)) }

fn accents(cx: &Vx, now: &str) -> View {
    let dots = ui::line(2.0, ACCENTS.iter().map(|&(value, label, color)| {
        let face: View = if value == "multicolor" {
            // Four of the colors in one dot.
            let part = |n: usize| { let c = ACCENTS[n].2; Border::new().width(8.0).height(8.0).corner_radius(4.0).background(Color::rgb(c.0, c.1, c.2)) };
            ui::column(2.0, vec![ui::line(2.0, vec![part(1).into(), part(4).into()]).into(), ui::line(2.0, vec![part(6).into(), part(7).into()]).into()]).width(18.0).into()
        } else { dot(color).into() };
        let ring = Border::new().padding(Thickness::xy(3.0, 3.0)).corner_radius(14.0).border_thickness(2.0)
            .border_brush(if value == now { Brush::from(ThemeBrush::PrimaryText) } else { Color::argb(0, 0, 0, 0).into() }).content(face);
        Button::new().style(ButtonStyle::Subtle).padding(Thickness::xy(2.0, 2.0)).content(ring).automation_name(tr(label))
            .on_click(on(cx, move |a, c| change(a, c, "accent", value.to_string()))).tooltip(tr(label))
    }).collect());
    let chosen = ACCENTS.iter().find(|c| c.0 == now).map_or("", |c| c.1);
    ui::column(4.0, vec![dots.into(), ui::live(chosen).into()]).into()
}

fn appearance(a: &App, cx: &Vx) -> Option<View> {
    let (s, look) = (&a.set, &a.set.look);
    let off = look["ready"] == Value::Bool(false) || !a.lib.awake();
    let picker = |name: &str, key: &'static str, all: &[(&str, &str)]| -> Vec<View> {
        let all: Vec<_> = all.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
        vec![ui::choose(cx, name, &all, look.s(key), move |a, c, v| change(a, c, key, v)).min_width(150.0).into()]
    };
    let glass = (!look.s("glass").is_empty()).then(|| {
        let mut under = vec![tiles(cx, "glass", &[("clear", "Clear"), ("tinted", "Tinted")], look.s("glass"))];
        if look.s("transparency") == "1" {
            under.insert(0, small("Reduce transparency is on, which hides the glass. Turn it off below to see it.").into());
        }
        ui::row(strong("Liquid Glass").into(), under, vec![])
    });
    let title = |p: &str| std::path::Path::new(p).file_stem().map_or(String::new(), |n| n.to_string_lossy().trim_start_matches("RWSM-").into());
    let mut pictures: Vec<_> = look["pictures"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|p| (p.to_string(), title(p))).collect();
    // One of the user's own, from the button, is listed while it is the wallpaper.
    let now = look.s("wallpaper");
    if !now.is_empty() && pictures.iter().all(|p| p.0 != now) { pictures.push((now.to_string(), title(now))); }
    let mut wallpaper: Vec<View> = vec![];
    if !pictures.is_empty() {
        wallpaper.push(ui::choose(cx, "Wallpaper", &pictures, look.s("wallpaper"), |a, c, v| change(a, c, "wallpaper", v)).min_width(150.0).into());
    }
    wallpaper.push(button(cx, "Choose a picture…", |_, c| task(c, || api::post("/api/dialog/wallpaper", ""), |a, c, r| {
        if r.b("cancelled") { return; }
        took(a, c, r);
    })).into());
    let note = if s.on[DESKTOP] { "The picture on the Mac's desktop." } else { "Shows in Mac mode. App windows have a plain backdrop." };
    card(vec![
        off.then(|| row("macOS isn't running", "Your changes are saved and applied when macOS runs again.", vec![])).flatten(),
        Some(ui::row(strong("Appearance").into(), vec![tiles(cx, "theme", &[("auto", "Auto"), ("light", "Light"), ("dark", "Dark")], look.s("theme"))], vec![])),
        glass,
        row("Reduce transparency", "Solid backgrounds instead of see-through ones, which saves graphics work. Mac apps that are open change when you reopen them.", vec![
            ToggleSwitch::new().automation_name(tr("Reduce transparency")).is_on(look.s("transparency") == "1").on_content(tr("On")).off_content(tr("Off")).min_width(0.0)
                .on_toggled(on_value(cx, |a, c, on: bool| {
                    // Unknown counts as off, so drawing the switch changes nothing.
                    if (a.set.look.s("transparency") == "1") != on { change(a, c, "transparency", if on { "1" } else { "0" }.into()) }
                })).into(),
        ]),
        Some(ui::row(strong("Accent color").into(), vec![accents(cx, look.s("accent"))], vec![])),
        row("Icon & widget style", "How app icons and widgets look in macOS.", picker("Icon & widget style", "icons", &[("default", "Default"), ("dark", "Dark"), ("clear", "Clear"), ("tinted", "Tinted")])),
        row("Sidebar icon size", "In Finder and other apps with a sidebar.", picker("Sidebar icon size", "sidebar", &[("1", "Small"), ("2", "Medium"), ("3", "Large")])),
        row("Show scroll bars", "In Mac apps.", picker("Show scroll bars", "scrollbars", &[("Automatic", "Automatically"), ("WhenScrolling", "When scrolling"), ("Always", "Always")])),
        row("Wallpaper", note, wallpaper),
    ])
}

fn refresh_look(cx: &Cx) {
    task(cx, || api::get("/api/settings/appearance"), |a, cx, r| {
        if let Some(r) = r { a.set.look = r; }
        watch_look(a, cx);
    });
}

/// While macOS isn't running its values are asked for again, so that they are its own when it is.
fn watch_look(a: &mut App, cx: &Cx) {
    if a.page != Page::Settings { return a.cancel(LOOK); }
    a.after(cx, LOOK, 3000, |a, c| if a.set.look.b("ready") && a.lib.awake() { watch_look(a, c) } else { refresh_look(c) });
}

fn change(a: &mut App, cx: &Cx, key: &'static str, value: String) {
    // A control also says so when it's only drawn that way.
    if a.set.look.s(key) == value { return; }
    a.set.look[key] = json!(value);
    task(cx, move || api::post("/api/settings/appearance", &format!("{key} {value}")), took);
}

/// macOS' answer to a change: everything it has chosen now.
fn took(a: &mut App, cx: &Cx, r: Option<Value>) {
    if r.ok() { a.set.look = r.unwrap_or_default(); return; }
    a.toast(cx, &r.error_or("Couldn't change the setting."), Tone::Bad);
    refresh_look(cx);
}

fn performance(s: &State, cx: &Vx) -> Option<View> {
    let named = |name: &str, field: ComboBox| -> View { field.header(small(name)).min_width(150.0).into() };
    let resources = (!s.resources.is_null()).then(|| {
        let r = &s.resources;
        let (mem, cpus) = (r.n("memory_mib") as i64, r.n("cpus") as i64);
        let default = rwsm_runtime::setup_rules::memory_mib(r.n("host_mib") as u64, "") as i64;
        let memory: Vec<_> = choices(&[4096, 5120, 6144, 8192, 10240, 12288, 16384, 20480, 24576, 32768, 49152, 65536], 4096, r.n("max_mib") as i64, mem)
            .into_iter().map(|m| (m.to_string(), memory_label(m, default))).collect();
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
        let side = {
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

fn help(a: &App, cx: &Vx) -> Vec<Option<View>> {
    let s = &a.set;
    let report = card(vec![row("Diagnostic report", "Collects logs, with your user name and file paths removed.",
        vec![button(cx, "Save", |_, c| task(c, || api::post("/api/diagnostics/export", ""), |a, c, r| {
            if r.ok() { a.toast(c, &format!("Report saved to {}", r.s("path")), Tone::Ok) } else { a.toast(c, "Couldn't save the report.", Tone::Bad) }
        })).into()])]);

    let about = ui::line(16.0, vec![ui::logo(48.0), ui::column(2.0, vec![
        strong("RWSM").font_size(20.0).into(),
        ui::soft("Rust Windows Subsystem for macOS").into(),
    ]).vertical_alignment(VerticalAlignment::Center).into()]);
    let value = |name: &str, value: String| (!value.is_empty()).then(|| ui::row(strong(name).into(), vec![], vec![ui::soft(&value).into()]));
    let (cores, memory) = (s.resources.n("host_cpus"), (s.resources.n("host_mib") / 1024.0).round());
    let link = |name: &str, to: &str| -> View {
        HyperlinkButton::new().content(tr(name)).navigate_uri(to).expect("a valid address").into()
    };
    let info = card(vec![
        Some(about.into()),
        value("Version", rwsm_runtime::VERSION.into()),
        value("macOS", a.lib.macos.clone()),
        value("Graphics", s.graphics.s("gpu").into()),
        value("This PC", if cores > 0.0 { format!("{memory} GB · {cores} {}", tr("CPU cores")) } else { String::new() }),
        row("RWSM folder", &paths::root().display().to_string(), vec![button(cx, "Open", |a, c| {
            if std::process::Command::new("explorer").arg(paths::root()).spawn().is_err() { a.toast(c, "Couldn't open the folder.", Tone::Bad); }
        }).into()]),
        row("Open source", "macOS belongs to Apple; RWSM is independent of Apple and Microsoft.", vec![
            link("GitHub", "https://github.com/MaxismoNotFound/RWSM"),
            link("Licences", "https://github.com/MaxismoNotFound/RWSM/blob/main/THIRD_PARTY_NOTICES.md"),
        ]),
    ]);
    vec![report, heading("About RWSM"), info]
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
    refresh_shortcuts(cx);
    refresh_look(cx);
}

pub fn closed(a: &mut App) {
    a.cancel(LOOK);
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
    // WinUI keeps 154 wide even around a short On/Off, which left the switches short of the right edge of the others.
    ToggleSwitch::new().automation_name(tr(name)).is_on(s.on[n]).on_content(tr("On")).off_content(tr("Off")).min_width(0.0)
        .on_toggled(on_value(cx, move |a, c, on| flip(a, c, n, on))).into()
}

/// Mac mode on the home page: a switch without words.
pub fn mac_mode_toggle(a: &App, cx: &Vx) -> ToggleSwitch {
    ToggleSwitch::new().automation_name(tr("Mac mode")).is_on(a.set.on[DESKTOP]).on_content("").off_content("").min_width(0.0)
        .on_toggled(on_value(cx, |a, c, on| flip(a, c, DESKTOP, on)))
}

/// As the service says, for that switch.
pub fn mac_mode_is(s: &mut State, on: bool) { s.on[DESKTOP] = on; }

/// What the service then says is what the switch shows.
fn flip(a: &mut App, cx: &Cx, n: usize, on: bool) {
    // A switch also says so when it's only drawn that way.
    if a.set.on[n] == on { return; }
    // An answer on its way from before would put the switch back.
    a.lib.forget_pending();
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

fn refresh_shortcuts(cx: &Cx) { task(cx, || api::get("/api/settings/desktop-shortcuts"), |a, _, r| if let Some(r) = r { a.set.shortcuts = r; }); }

fn set_shortcuts(a: &mut App, cx: &Cx, want: String) {
    if a.set.shortcuts.s("setting") == want { return; }
    a.set.shortcuts["setting"] = json!(want);
    task(cx, move || api::post("/api/settings/desktop-shortcuts", &want), |a, cx, r| {
        if !r.ok() { a.toast(cx, FAILED, Tone::Bad); }
        refresh_shortcuts(cx);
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

fn memory_label(mib: i64, default: i64) -> String {
    let gb = if mib % 1024 == 0 { (mib / 1024).to_string() } else { format!("{:.1}", mib as f64 / 1024.0) };
    format!("{gb} GB{}", if mib == default { " (default)" } else { "" })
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
pub const UNKNOWN_DRIVER: &str = "This version of macOS has a new graphics driver that RWSM can't use yet, so Mac apps run without GPU acceleration: slower, with no 3D or WebGL. RWSM goes back to the GPU by itself when an update supports it.";
fn graphics_note(g: &Value) -> String {
    let lost = g.n("gpu_lost");
    if g.s("mode") == "reims-vgpu" {
        let gpu = if g.s("gpu").is_empty() { String::new() } else { format!(" on {}", g.s("gpu")) };
        let mut note = format!("GPU acceleration{gpu}.");
        note += " If Mac windows stay black, compatible graphics draw them without the GPU (slower, no 3D).";
        if lost > 0.0 {
            note += " The GPU stopped drawing today and RWSM restarted macOS";
            note += if lost > 1.0 { "." } else { "; if it happens again, RWSM switches to compatible graphics." };
        }
        return note;
    }
    let why = match g["fallback"].s("reason") {
        // Whole texts, so that they are translated.
        "unknown-driver" => return UNKNOWN_DRIVER.into(),
        "no-vulkan" => return "Compatible graphics are on because Windows has no Vulkan driver for this PC's graphics. Install the newest graphics driver, then turn GPU acceleration back on.".into(),
        "driver-crash" => return "Compatible graphics are on because the PC's graphics driver crashed. Install the newest graphics driver, then turn GPU acceleration back on.".into(),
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
        assert_eq!((memory_label(8192, 8192), memory_label(5120, 8192), memory_label(4608, 8192)), ("8 GB (default)".into(), "5 GB".into(), "4.5 GB".into()));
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
    fn graphics_say_why() {
        assert!(graphics_note(&json!({ "mode": "reims-vgpu", "gpu": "G", "gpu_lost": 1 })).ends_with("switches to compatible graphics."));
        assert!(graphics_note(&json!({ "mode": "vmware-svga", "fallback": { "reason": "device-lost" } })).ends_with("twice."));
        for reason in ["unknown-driver", "no-vulkan", "driver-crash"] {
            let note = graphics_note(&json!({ "mode": "vmware-svga", "fallback": { "reason": reason } }));
            assert!(include_str!("../../../packaging/i18n/keys.json").contains(&note), "{note}");
        }
    }
}
