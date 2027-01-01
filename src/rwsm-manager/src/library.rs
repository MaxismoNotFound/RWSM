//! The app library: the shelf of Mac apps, the apps that come with macOS, installing, and the runtime's state.
use rwsm_runtime::api::{self, Json};
use crate::edit;
use crate::folders::{self, Which};
use crate::i18n::tr;
use crate::ui::{self, Tone};
use crate::{settings, task, App as Window, Cx, Msg, Page, Vx};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows_reactor::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

struct Builtin { id: &'static str, name: &'static str, path: &'static str }
const fn builtin(id: &'static str, name: &'static str, path: &'static str) -> Builtin { Builtin { id, name, path } }

/// Shown in the System Apps folder, as long as the user leaves them there.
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

pub const NOT_RESPONDING: &str = "RWSM's background service isn't responding. Close and reopen RWSM.";
const AWAKE: [&str; 5] = ["ready", "waiting_for_guest", "setup_attention", "booting", "starting"];

// Timer keys.
const RUNTIME: usize = 10;
const APPS: usize = 11;
const INSTALL: usize = 12;
const ICONS: usize = 13;
const OPENING: usize = 1000;

pub const TILE: (f64, f64) = (156.0, 164.0);
const ICON: f64 = 76.0;

#[derive(Clone, PartialEq, Debug)]
struct App { id: String, name: String, version: String, arm64: bool }

#[derive(Clone, PartialEq, Debug)]
struct Install { percent: u32, stage: String, file: String }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What { App, Builtin(&'static str), Suggest(usize), System, Mine(usize), Installing(u32) }

#[derive(Clone, PartialEq, Debug)]
pub struct Tile { pub what: What, pub id: String, name: String, tip: String, note: String, busy: bool, running: bool }

#[derive(Default)]
pub struct State {
    apps: Vec<App>,
    pub runtime: String,
    setup: Option<(bool, String, f64)>,   // running, state, percent
    pub macos: String,   // its version, empty when it isn't known yet
    unknown_driver: bool,
    pub memory: (f64, f64),               // in use, of (MB)
    pub storage: Option<Value>,
    busy: HashSet<String>,
    running: HashSet<String>,
    install: Option<Install>,
    last_job: i64,
    runtime_seq: u64,
    icons: HashMap<String, Icon>,
    opened: usize,
    slow_disk_said: bool,
    refs: RefCell<Vec<ElementRef>>,
    pub folders: Vec<folders::Folder>,
    pub system: folders::System,
    pub open: Option<folders::Open>,
    pub press: Option<folders::Press>,
    pub edit: edit::State,
    pub hidden_button: ElementRef,
}

#[derive(Default)]
struct Icon { picture: Option<EncodedImage>, registered: bool, tries: usize, next: Option<Instant>, asked: bool }

impl State {
    /// Runtime answers still on their way are no longer wanted.
    pub fn forget_pending(&mut self) { self.runtime_seq += 1; }
    pub fn awake(&self) -> bool { AWAKE.contains(&self.runtime.as_str()) }
    /// The nth tile: of the shelf, or from folders::INSIDE of the open folder.
    pub fn tile(&self, n: usize) -> ElementRef {
        let mut refs = self.refs.borrow_mut();
        while refs.len() <= n { refs.push(ElementRef::new()); }
        refs[n].clone()
    }
}

// ---------- the shelf ----------
pub fn shelf(a: &Window, cx: &mut Vx) -> View {
    let s = &a.lib;
    let idle = s.open.is_none();   // behind an open folder nothing takes the keyboard
    let (tone, state, action) = status(s);
    let mut line = vec![ui::dot(tone), ui::soft(&state).automation_live_setting(AutomationLiveSetting::Polite).vertical_alignment(VerticalAlignment::Center).into()];
    if let Some(name) = action {
        line.push(ui::link(cx, name, |a, c| if a.lib.runtime == "crashed" { settings::start_runtime(c) } else { a.go(c, Page::Setup) }).is_enabled(idle).into());
    }
    let awake = s.awake();
    let can = idle && !["", "unknown", "not_installed", "stopping"].contains(&s.runtime.as_str());
    let power = if awake { ui::icon_button(cx, "\u{E71A}", "Shut down", |a, _| settings::shut_down(a)) }
        else { ui::icon_button(cx, "\u{E768}", "Wake", |_, c| settings::start_runtime(c)) };
    let head = Grid::new().columns([GridLength::Auto, GridLength::Auto, GridLength::Auto, GridLength::STAR, GridLength::Auto]).column_spacing(16.0).children((
        ui::logo(64.0),
        ui::column(2.0, vec![ui::title("RWSM").into(), ui::line(8.0, line).into()]).grid_column(1).vertical_alignment(VerticalAlignment::Center),
        Border::new().grid_column(2).vertical_alignment(VerticalAlignment::Center).content(power.is_enabled(can).tooltip(tr(if awake { "Shut down" } else { "Wake" }))),
        ui::line(12.0, vec![
            ui::line(4.0, vec![
                ui::icon_button(cx, "\u{E7F4}", "Quick desktop", mac_mode).is_enabled(idle && s.runtime != "not_installed").tooltip(tr("Quick desktop")),
                settings::mac_mode_toggle(a, cx).is_enabled(idle && s.runtime != "not_installed").vertical_alignment(VerticalAlignment::Center).tooltip(tr("Mac mode")),
            ]).into(),
            ui::accent(cx, "Install an app", |_, c| add_app(c)).is_enabled(idle).tooltip(tr("or drop a file")),
            ui::icon_button(cx, "\u{E713}", "Settings", |a, c| a.go(c, Page::Settings)).is_enabled(idle).element_ref(&a.focus).tooltip(tr("Settings")),
        ]).grid_column(4).vertical_alignment(VerticalAlignment::Center),
    ));
    let mut top = vec![head.into()];
    top.extend(ui::incomplete());
    if s.unknown_driver { top.push(ui::notice(InfoBarSeverity::Warning, settings::UNKNOWN_DRIVER)); }
    let band = Border::new().background(ThemeBrush::CardBackground).border_brush(ThemeBrush::CardStroke).border_thickness(Thickness::new(0.0, 0.0, 0.0, 1.0))
        .padding(Thickness::xy(24.0, 18.0)).content(ui::column(12.0, top));
    let mut names = vec![ui::title("Apps").font_size(20.0).into()];
    let count = s.apps.iter().filter(|a| !in_system(s, &a.id) && !hidden(s, &a.id)).count();
    if count > 0 { names.push(ui::soft(&count.to_string()).font_size(14.0).margin(Thickness::new(0.0, 0.0, 0.0, 2.0)).vertical_alignment(VerticalAlignment::Bottom).into()); }
    let grid = tiles(a, cx, shelf_tiles(s), 0, columns(a.width));
    let page = Grid::new().rows([GridLength::Auto, GridLength::Auto, GridLength::STAR]).children((
        band,
        Grid::new().grid_row(1).margin(Thickness::new(32.0, 16.0, 24.0, 8.0)).columns([GridLength::STAR, GridLength::Auto]).children((
            ui::line(8.0, names).vertical_alignment(VerticalAlignment::Center),
            arrange(a, cx, idle).grid_column(1),
        )),
        ScrollViewer::new().grid_row(2).content(grid),
    ));
    let mut layers = vec![keyed("page", page)];
    layers.extend(folders::overlay(a, cx));
    Grid::new().keyed_children(layers).into()
}

/// The hidden apps, and the pencil that starts and ends edit mode.
fn arrange(a: &Window, cx: &mut Vx, idle: bool) -> StackPanel {
    let s = &a.lib;
    let width = a.width;
    let hidden = ui::icon_button(cx, "\u{ED1A}", "Hidden apps", move |a, c| folders::open(a, c, Which::Hidden, 0, Some((width - 80.0, 170.0))))
        .is_enabled(idle).element_ref(&s.hidden_button).tooltip(tr("Hidden apps"));
    let name = if s.edit.on { "Done" } else { "Edit apps" };
    let pencil = ui::icon_button(cx, "\u{E70F}", name, edit::toggle).is_enabled(idle);
    let pencil = if s.edit.on { pencil.style(ButtonStyle::Accent) } else { pencil };
    ui::line(4.0, vec![hidden.into(), pencil.tooltip(tr(name)).into()])
}

/// macOS's whole desktop on the whole screen, until the user leaves fullscreen there.
fn mac_mode(a: &mut Window, cx: &Cx) {
    // The service opens that window: it may come in front of this one.
    unsafe { AllowSetForegroundWindow(ASFW_ANY); }
    a.toast(cx, "Opening the Mac desktop. Press F11 or Alt+Enter to leave Mac mode.", Tone::Faint);
    task(cx, || api::post("/api/desktop/open", "fullscreen"), |a, c, r| if !r.ok() { a.toast(c, &r.error_or("Couldn't open the macOS desktop."), Tone::Bad); });
}

/// The shelf's tiles in one row.
pub fn columns(width: f64) -> usize { ((width - 48.0) / TILE.0).max(1.0) as usize }

/// The arrow keys go from tile to tile, as in a list; Tab does too. `base` numbers the first one.
pub fn tiles(a: &Window, cx: &Vx, tiles: Vec<Tile>, base: usize, cols: usize) -> View {
    let s = &a.lib;
    let (count, inside) = (tiles.len(), base == folders::INSIDE);
    let in_hidden = inside && s.open.as_ref().is_some_and(|o| o.which == Which::Hidden);
    let views: Vec<KeyedView> = tiles.into_iter().enumerate().map(|(i, t)| {
        let keys = cx.sender();
        let editing = s.edit.on;
        let key = if t.id.is_empty() { format!("{:?}{}", t.what, t.name) } else { t.id.clone() };
        // An installing tile's key stays the same while its percentage moves.
        let key = if let What::Installing(_) = t.what { "installing".into() } else if let What::Mine(n) = t.what { format!("folder{n}") } else { key };
        let ((x, y), opacity, slides) = folders::placement(a, base + i, count);
        let (tilt, pace) = edit::swing(&s.edit, &key);
        let frame = Border::new().translation(x, y).opacity(opacity).wiggle(tilt, pace);
        let frame = if slides { frame.translation_transition(edit::SLIDE) } else { frame };
        let mut layers = vec![tile(a, cx, base + i, &t)];
        if editing { layers.extend(badge(cx, &t, in_hidden)); }
        let view = frame.on_preview_key_down(RoutedCallback::new(move |k: KeyEventInfo| {
            let step = match k.key { VirtualKey::LEFT => (-1, 0), VirtualKey::RIGHT => (1, 0), VirtualKey::UP => (0, -1), VirtualKey::DOWN => (0, 1), _ => return false };
            // In edit mode, Ctrl+arrows move the tile itself.
            let carry = editing && !in_hidden && k.modifiers == InputModifiers::CONTROL;
            (carry || k.modifiers == InputModifiers::NONE) && keys.send(Msg::new(move |a, c| {
                let to = i as isize + step.0 + step.1 * cols as isize;
                if !(0..count as isize).contains(&to) { return; }
                if carry {
                    if inside { folders::move_inside(a, c, i, to as usize); } else { edit::move_tile(a, c, i, to as usize); }
                    a.focus_page(c, move |a| a.lib.tile(base + to as usize));
                }
                else { _ = a.lib.tile(base + to as usize).request_focus(); }
            }))
        })).content(Grid::new().children(layers));
        keyed(key, with_menu(s, cx, view.into(), t, base + i, inside))
    }).collect();
    VariableSizedWrapGrid::new().orientation(Orientation::Horizontal).item_width(TILE.0).item_height(TILE.1)
        .margin(Thickness::new(if inside { 16.0 } else { 24.0 }, 0.0, if inside { 16.0 } else { 24.0 }, 16.0)).keyed_children(views).into()
}

/// The round button on a tile's corner in edit mode: hides an app, or in the hidden apps brings it back.
/// On a folder of the user's it deletes the folder.
fn badge(cx: &Vx, t: &Tile, back: bool) -> Option<View> {
    let folder = if let What::Mine(n) = t.what { Some(n) } else { None };
    if folder.is_none() && !hideable(t) { return None; }
    let (name, glyph) = if folder.is_some() { ("Delete folder", "\u{E74D}") } else if back { ("Show again", "\u{E710}") } else { ("Hide", "\u{E738}") };
    let id = t.id.clone();
    let dot = Border::new().width(22.0).height(22.0).corner_radius(11.0).background(Color::rgb(142, 142, 147))
        .content(FontIcon::new().glyph(glyph).font_size(10.0).foreground(Color::rgb(255, 255, 255))
            .horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center));
    Some(Button::new().style(ButtonStyle::Subtle).padding(0.0).min_width(0.0).min_height(0.0).margin(Thickness::new(26.0, 6.0, 0.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Left).vertical_alignment(VerticalAlignment::Top)
        .automation_name(format!("{} {}", tr(name), t.name)).content(dot)
        .on_click(cx.callback(move |()| { let id = id.clone(); Msg::new(move |a, c| match folder {
            Some(n) => folders::delete(a, c, n),
            None => set_hidden(a, c, &id, !back),
        }) })).into())
}

/// An app, or one that's offered. Folders stay.
fn hideable(t: &Tile) -> bool { matches!(t.what, What::App | What::Builtin(_) | What::Suggest(_)) }

fn hidden(s: &State, id: &str) -> bool { s.edit.hidden.iter().any(|h| h == id) }

fn set_hidden(a: &mut Window, cx: &Cx, id: &str, hide: bool) {
    a.lib.edit.hidden.retain(|h| h != id);
    if hide { a.lib.edit.hidden.push(id.into()); }
    folders::save(a, cx);
    // A panel with nothing left in it closes.
    if a.lib.open.as_ref().is_some_and(|o| folder_tiles(&a.lib, o.which).is_empty()) { folders::close(a, cx); }
}

/// On the frame around the tile: a menu on the button itself would open with a click.
fn with_menu(s: &State, cx: &Vx, view: View, t: Tile, n: usize, inside: bool) -> View {
    let in_mine = inside && matches!(s.open.as_ref().map(|o| o.which), Some(Which::Mine(_)));
    let mut items = vec![MenuItem::item("open", tr("Open"))];
    let in_hidden = inside && s.open.as_ref().is_some_and(|o| o.which == Which::Hidden);
    match t.what {
        _ if in_hidden => items.push(MenuItem::item("show", tr("Show again"))),
        What::Suggest(_) => {}
        What::App if in_mine => items.extend([MenuItem::item("out", tr("Remove from folder")), MenuItem::item("remove", tr("Uninstall"))]),
        What::App => {
            if inside {
                items.push(MenuItem::item("out", tr("Remove from folder")));
            } else {
                items.push(MenuItem::item("new", tr("New folder")));
                let into = s.folders.iter().enumerate().map(|(i, f)| MenuItem::item(format!("to{i}"), folders::name(f)))
                    .chain([MenuItem::item("system", s.system.title())]);
                items.push(MenuItem::submenu("add", tr("Add to folder"), into));
            }
            items.push(MenuItem::item("remove", tr("Uninstall")));
        }
        What::Mine(_) => items.push(MenuItem::item("delete", tr("Delete folder"))),
        What::System if s.system != Default::default() => items.push(MenuItem::item("restore", tr("Restore default apps"))),
        What::Builtin(_) => items.push(MenuItem::item("out", tr("Remove from folder"))),
        _ => return view,
    }
    if !in_hidden && hideable(&t) { items.push(MenuItem::item("hide", tr("Hide"))); }
    let count = s.folders.len();
    view.menu(Menu::new(items, cx.callback(move |k: Key| {
        let (t, to) = (t.clone(), (0..count).find(|i| k == Key::from(format!("to{i}"))));
        let is = |name: &str| k == Key::from(name.to_string());
        let what = ["open", "out", "new", "remove", "delete", "system", "restore", "hide", "show"].into_iter().find(|name| is(name));
        Msg::new(move |a, c| match (what, to) {
            (Some("open"), _) => activate(a, c, t, n, None),
            (Some("remove"), _) => remove(c, t),
            (Some("hide"), _) => set_hidden(a, c, &t.id, true),
            (Some("show"), _) => set_hidden(a, c, &t.id, false),
            (Some("system"), _) => { into_system(&mut a.lib, &t.id, true); folders::save(a, c); }
            (Some("restore"), _) => { a.lib.system = Default::default(); folders::save(a, c); }
            (Some("out"), _) if a.lib.open.as_ref().is_some_and(|o| o.which == Which::System) => { into_system(&mut a.lib, &t.id, false); folders::save(a, c); }
            (Some("out"), _) => {
                // The folder goes with its last app.
                if let Some(Which::Mine(f)) = a.lib.open.as_ref().map(|o| o.which) {
                    if a.lib.folders.get(f).is_some_and(|f| f.1.len() == 1) { a.lib.open = None; }
                }
                folders::put(&mut a.lib.folders, &t.id, None);
                folders::save(a, c);
            }
            (Some("new"), _) => { folders::create(&mut a.lib.folders, &[&t.id]); folders::save(a, c); }
            (Some("delete"), _) => if let What::Mine(f) = t.what { folders::delete(a, c, f); },
            (_, Some(f)) => { folders::put(&mut a.lib.folders, &t.id, Some(f)); folders::save(a, c); }
            _ => {}
        })
    })))
}

fn tile(a: &Window, cx: &Vx, n: usize, t: &Tile) -> View {
    let s = &a.lib;
    let glyph = |g: &str| Border::new().width(ICON).height(ICON).corner_radius(18.0).background(ThemeBrush::CardBackground).border_brush(ThemeBrush::CardStroke).border_thickness(1.0)
        .content(FontIcon::new().glyph(g).font_size(28.0)).into();
    // A folder shows its first four apps.
    let four = |apps: Vec<(&str, &str)>| -> View {
        let small = apps.into_iter().take(4).enumerate().map(|(i, (id, name))| {
            Border::new().grid_column(i as i32 % 2).grid_row(i as i32 / 2).content(picture(s, id, name, 26.0)).into()
        }).collect::<Vec<View>>();
        Border::new().width(ICON).height(ICON).corner_radius(18.0).background(ThemeBrush::CardBackground).border_brush(ThemeBrush::CardStroke).border_thickness(1.0).padding(9.0)
            .content(Grid::new().rows([GridLength::STAR; 2]).columns([GridLength::STAR; 2]).children(small)).into()
    };
    let icon: View = match t.what {
        What::App | What::Builtin(_) => picture(s, &t.id, &t.name, ICON),
        What::Suggest(n) => glyph(["\u{E774}", "\u{E719}"][n]),
        What::System => four(folder_tiles(s, Which::System).iter().map(|t| (t.id.as_str(), t.name.as_str())).collect::<Vec<_>>()),
        What::Mine(f) => four(folder_tiles(s, Which::Mine(f)).iter().map(|t| (t.id.as_str(), t.name.as_str())).collect::<Vec<_>>()),
        What::Installing(percent) => ProgressRing::new().is_indeterminate(false).value(percent as f64).width(64.0).height(64.0).margin(6.0).into(),
    };
    let one = |t: TextBlock| t.text_wrapping(TextWrapping::NoWrap).text_trimming(TextTrimming::CharacterEllipsis).horizontal_alignment(HorizontalAlignment::Center);
    let note = TextBlock::new().text(&t.note).font_size(12.0).max_width(TILE.0 - if t.running { 48.0 } else { 32.0 });
    let note = if t.busy { note.foreground(ThemeBrush::AccentText) } else { note.opacity(ui::SOFT) };
    let mut under = vec![one(note).into()];
    if t.running { under.insert(0, ui::dot(Tone::Ok)); }
    let content: View = ui::column(4.0, vec![
        // Its own layer, so only the icon hops.
        Border::new().hop(if t.busy && edit::animations() { edit::HOP } else { 0.0 })
            .horizontal_alignment(HorizontalAlignment::Center).content(icon).into(),
        one(TextBlock::new().text(&t.name).font_weight(FontWeight::SEMI_BOLD).max_width(TILE.0 - 24.0).margin(Thickness::new(0.0, 6.0, 0.0, 0.0))).into(),
        ui::line(6.0, under).horizontal_alignment(HorizontalAlignment::Center).into(),
    ]).vertical_alignment(VerticalAlignment::Center).into();
    let shelf = n < folders::INSIDE;
    let drags = matches!(t.what, What::App | What::Mine(_) | What::System) || s.edit.on && matches!(t.what, What::Suggest(_));
    // In edit mode the apps in a folder are dragged too.
    let drags = if shelf { drags } else { s.edit.on && s.open.as_ref().is_some_and(|o| o.which != Which::Hidden) };
    let content = if drags { folders::draggable(a, cx, n, t, content) } else { content };
    let button = Button::new().style(ButtonStyle::Subtle).width(TILE.0 - 8.0).height(TILE.1 - 8.0).padding(0.0).element_ref(&s.tile(n))
        .is_enabled(!shelf || s.open.is_none())
        .automation_name(if t.note.is_empty() { t.name.clone() } else { format!("{}, {}", t.name, t.note) })
        .content(content)
        .on_click(cx.callback({ let t = t.clone(); move |()| { let t = t.clone(); Msg::new(move |a, c| activate(a, c, t, n, None)) } }));
    if t.tip.is_empty() { button.into() } else { button.tooltip(&t.tip) }
}

/// The app's icon, or its first letter until there is one.
fn picture(s: &State, id: &str, name: &str, size: f64) -> View {
    if let Some(png) = s.icons.get(id).and_then(|i| i.picture.clone()) { return Image::new().source_data(png).width(size).height(size).into(); }
    let letter: String = name.trim().chars().next().unwrap_or('?').to_uppercase().collect();
    Border::new().width(size).height(size).corner_radius(size / 4.0).background(ThemeBrush::Accent)
        .content(TextBlock::new().text(letter).font_size(size * 0.4).font_weight(FontWeight::SEMI_BOLD).foreground(ThemeBrush::SolidBackground)
            .horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center)).into()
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

fn comes_with_macos(id: &str) -> bool { SYSTEM_APPS.iter().any(|b| b.id == id) }

fn in_system(s: &State, id: &str) -> bool { s.system.holds(id, comes_with_macos(id)) }

/// Puts an app in the System Apps folder, out of the user's own, or takes it out of it.
pub fn into_system(s: &mut State, id: &str, inside: bool) {
    if inside { folders::put(&mut s.folders, id, None); }
    s.system.put(id, inside, comes_with_macos(id));
}

fn count_note(n: usize) -> String { tr(&if n == 1 { "1 app".into() } else { format!("{n} apps") }) }

pub fn shelf_tiles(s: &State) -> Vec<Tile> {
    let plain = |what, name: String, tip: String, note: String| Tile { what, id: String::new(), name, tip, note, busy: false, running: false };
    let filed = |id: &str| s.folders.iter().any(|f| f.1.iter().any(|a| a == id));
    let mut tiles: Vec<Tile> = s.apps.iter().filter(|a| !in_system(s, &a.id) && !filed(&a.id)).map(|a| app_tile(s, a)).collect();
    for (n, f) in s.folders.iter().enumerate() {
        let apps = folder_tiles(s, Which::Mine(n)).len();
        if apps > 0 { tiles.push(plain(What::Mine(n), folders::name(f), String::new(), count_note(apps))); }
    }
    tiles.push(plain(What::System, s.system.title(), String::new(), count_note(folder_tiles(s, Which::System).len())));
    if let Some(i) = &s.install {
        let stage = if i.stage.is_empty() { "Installing…" } else { &i.stage };
        tiles.push(plain(What::Installing(i.percent), app_name_of(&i.file), String::new(), tr(stage)));
    }
    for (n, b) in SUGGESTED.iter().enumerate() {
        let adding = s.install.as_ref().is_some_and(|i| i.file == file_name(b.path));
        if !adding && s.apps.iter().all(|a| a.id != b.id) { tiles.push(suggestion(n)); }
    }
    tiles.retain(|t| !hidden(s, &t.id));
    edit::sort(&s.edit.order, &mut tiles, |t| tile_keys(s, t));
    tiles
}

fn suggestion(n: usize) -> Tile {
    let b = &SUGGESTED[n];
    Tile { what: What::Suggest(n), id: b.id.into(), name: b.name.into(), tip: tr(&format!("Add {} to your apps", b.name)), note: tr("Built into macOS · Add"), busy: false, running: false }
}

/// What the user's order knows a tile by.
fn tile_keys(s: &State, t: &Tile) -> Vec<String> {
    match t.what {
        What::Mine(n) => s.folders.get(n).map(|f| f.1.clone()).unwrap_or_default(),
        What::System => vec!["system".into()],
        What::Installing(_) => Vec::new(),
        _ => vec![t.id.clone()],
    }
}

pub fn shelf_keys(s: &State) -> Vec<Vec<String>> { shelf_tiles(s).iter().map(|t| tile_keys(s, t)).collect() }

fn builtin_tile(s: &State, b: &Builtin) -> Tile {
    let (note, busy, running) = note(s, b.id, b.name, false);
    Tile { what: What::Builtin(b.path), id: b.id.into(), name: tr(b.name), tip: tr(b.name), note, busy, running }
}

/// What's in a folder. An app that left the library is not shown.
pub fn folder_tiles(s: &State, which: Which) -> Vec<Tile> {
    let mut tiles: Vec<Tile> = match which {
        Which::Hidden => return s.edit.hidden.iter().filter_map(|id| {
            s.apps.iter().find(|a| &a.id == id).map(|a| app_tile(s, a))
                .or_else(|| SYSTEM_APPS.iter().find(|b| b.id == id).map(|b| builtin_tile(s, b)))
                .or_else(|| SUGGESTED.iter().position(|b| b.id == id).map(suggestion))
        }).collect(),
        Which::Mine(n) => s.folders.get(n).map(|f| f.1.iter().filter_map(|id| s.apps.iter().find(|a| &a.id == id)).map(|a| app_tile(s, a)).collect()).unwrap_or_default(),
        Which::System => SYSTEM_APPS.iter().filter(|b| in_system(s, b.id)).map(|b| match s.apps.iter().find(|a| a.id == b.id) {
            Some(a) => app_tile(s, a),
            None => builtin_tile(s, b),
        }).chain(s.system.added.iter().filter(|id| !comes_with_macos(id)).filter_map(|id| s.apps.iter().find(|a| &a.id == id)).map(|a| app_tile(s, a))).collect(),
    };
    tiles.retain(|t| !hidden(s, &t.id));
    if which == Which::System { edit::sort(&s.edit.order, &mut tiles, |t| vec![t.id.clone()]); }
    tiles
}

pub fn activate(a: &mut Window, cx: &Cx, t: Tile, n: usize, at: Option<(f64, f64)>) {
    // In edit mode a click doesn't launch; folders still open.
    if a.lib.edit.on && hideable(&t) { return; }
    match t.what {
        What::App => open_app(a, cx, t.id, t.name),
        What::Builtin(path) => add_builtin(a, cx, &t.name, path),
        What::Suggest(n) => add_builtin(a, cx, SUGGESTED[n].name, SUGGESTED[n].path),
        What::System => folders::open(a, cx, Which::System, n, at),
        What::Mine(f) => folders::open(a, cx, Which::Mine(f), n, at),
        What::Installing(_) => {}
    }
}

fn remove(cx: &Cx, t: Tile) {
    task(cx, move || (api::post("/api/apps/remove", &t.id).ok(), t), |a, cx, (gone, t)| {
        if gone && a.lib.folders.iter().any(|f| f.1.contains(&t.id)) {
            a.lib.open = None;
            folders::put(&mut a.lib.folders, &t.id, None);
            folders::save(a, cx);
        }
        if gone && hidden(&a.lib, &t.id) { set_hidden(a, cx, &t.id, false); }
        a.toast(cx, &format!("Uninstalled {}.", t.name), Tone::Faint);
        refresh_apps(cx);
    });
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

// ---------- icons ----------
/// Notes which icons the tiles need. An app that just joined the library gets its real icon then.
fn want_icons(s: &mut State) {
    let apps: Vec<(String, bool)> = s.apps.iter().map(|a| (a.id.clone(), true))
        .chain(SYSTEM_APPS.iter().filter(|b| s.apps.iter().all(|a| a.id != b.id)).map(|b| (b.id.to_string(), false))).collect();
    for (id, registered) in apps {
        let i = s.icons.entry(id).or_insert_with(|| Icon { next: Some(Instant::now()), registered, ..Default::default() });
        if registered && !i.registered { i.registered = true; i.next = Some(Instant::now()); }
    }
}

/// Loads the icons that are due. One that isn't there yet (macOS still starting, the icon still being
/// made) is tried again soon, then less often.
fn load_icons(a: &mut Window, cx: &Cx) {
    a.after(cx, ICONS, 1000, load_icons);
    if a.page == Page::Setup { return; }
    let now = Instant::now();
    let due: Vec<String> = a.lib.icons.iter_mut().filter(|(_, i)| !i.asked && i.next.is_some_and(|t| t <= now))
        .map(|(id, i)| { i.asked = true; id.clone() }).collect();
    if due.is_empty() { return; }
    task(cx, move || due.into_iter().map(|id| {
        let png = api::http("GET", &format!("/api/apps/icon?id={}", url_encode(&id)), "").ok().filter(|r| r.0 == 200 && !r.1.is_empty()).map(|r| r.1);
        (id, png)
    }).collect::<Vec<_>>(), |a, _, loaded| {
        const RETRY_MS: [u64; 4] = [1500, 4000, 10000, 30000];
        for (id, png) in loaded {
            let Some(i) = a.lib.icons.get_mut(&id) else { continue };
            i.asked = false;
            match png {
                Some(png) => { i.picture = Some(EncodedImage::new(png)); i.next = None; i.tries = 0; }
                None => { i.next = Some(Instant::now() + Duration::from_millis(RETRY_MS[i.tries.min(3)])); i.tries += 1; }
            }
        }
    });
}

fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

// ---------- opening ----------
fn open_app(a: &mut Window, cx: &Cx, id: String, name: String) {
    if !a.lib.busy.insert(id.clone()) { return; }
    let ask = id.clone();
    task(cx, move || api::post("/api/apps/launch", &ask), move |a, cx, r| {
        match &r {
            None => a.toast(cx, NOT_RESPONDING, Tone::Bad),
            Some(v) if v["ok"] == Value::Bool(false) => a.toast(cx, &v.error_or(&format!("{name} couldn't open.")), Tone::Bad),
            Some(v) if !v.s("hint").is_empty() => a.toast(cx, v.s("hint"), Tone::Faint),
            _ => {}
        }
        a.lib.opened += 1;
        watch_opening(a, cx, OPENING + a.lib.opened, id, name, Instant::now(), false);
    });
}

/// "Opening…" stays until the app's window shows up (or give up after a while).
fn watch_opening(a: &mut Window, cx: &Cx, key: usize, id: String, name: String, since: Instant, mut checked: bool) {
    a.after(cx, key, 400, move |a, cx| {
        if a.lib.running.contains(&name) || since.elapsed() > Duration::from_secs(45) { a.lib.busy.remove(&id); return; }
        // No window after a while: ask macOS why instead of waiting in silence.
        if !checked && since.elapsed() > Duration::from_secs(20) {
            checked = true;
            let (ask, id, name) = (id.clone(), id.clone(), name.clone());
            task(cx, move || api::post("/api/apps/check", &ask), move |a, cx, r| {
                if a.lib.running.contains(&name) || !r.ok() { return; }
                if !["", "running"].contains(&r.s("reason")) {
                    a.cancel(key);
                    a.lib.busy.remove(&id);
                    a.toast(cx, Some(r.s("message")).filter(|m| !m.is_empty()).unwrap_or(&format!("{name} didn't open.")), Tone::Bad);
                } else if !r.s("message").is_empty() {
                    a.toast(cx, r.s("message"), Tone::Faint);
                }
            });
        }
        watch_opening(a, cx, key, id, name, since, checked);
    });
}

// ---------- installing ----------
fn add_app(cx: &Cx) {
    task(cx, || api::post("/api/dialog/pick-app", ""), |_, cx, pick| if pick.ok() { install_file(cx, pick.s("path").to_string()); });
}

fn add_builtin(a: &mut Window, cx: &Cx, name: &str, path: &'static str) {
    if a.lib.install.is_some() { a.toast(cx, "Another app is being added. One moment.", Tone::Faint); return; }
    let failed = format!("Couldn't add {name}.");
    task(cx, move || api::post("/api/apps/add-builtin", path), move |a, cx, r| install_started(a, cx, r, 5, file_name(path), &failed));
}

pub fn install_file(cx: &Cx, path: String) {
    let name = file_name(&path).to_string();
    let failed = format!("Couldn't install {name}.");
    task(cx, move || api::post("/api/apps/install", &path), move |a, cx, r| install_started(a, cx, r, 2, &name, &failed));
}

fn install_started(a: &mut Window, cx: &Cx, r: Option<Value>, percent: u32, file: &str, failed: &str) {
    if r.is_none() { a.toast(cx, NOT_RESPONDING, Tone::Bad); return; }
    if !r.ok() { a.toast(cx, &r.error_or(failed), Tone::Bad); return; }
    a.lib.install = Some(Install { percent, stage: "Getting ready".into(), file: file.into() });
    poll_install(a, cx);
}

/// Installs can also start from File Explorer, so the library always watches for them.
fn poll_install(a: &mut Window, cx: &Cx) {
    a.cancel(INSTALL);
    task(cx, || api::get("/api/apps/install/status"), |a, cx, r| {
        let job = r.n("job") as i64;
        if let Some(s) = r.filter(|_| job != 0) {
            let last = a.lib.last_job;
            if s.b("running") {
                a.lib.install = Some(Install { percent: s.n("percent") as u32, stage: s.s("stage").into(), file: s.s("file").into() });
            } else if s.b("done") && job != last && (a.lib.install.is_some() || last != 0) {
                install_finished(a, cx, &s);
            }
            if s.b("done") { a.lib.last_job = job; }
        } else if a.lib.last_job == 0 {
            a.lib.last_job = -1;
        }
        let ms = if a.lib.install.is_some() { 500 } else { 2000 };
        a.after(cx, INSTALL, ms, poll_install);
    });
}

fn install_finished(a: &mut Window, cx: &Cx, s: &Value) {
    a.lib.install = None;
    let list = |key: &str| -> Vec<String> { s["apps"].as_array().map(|a| a.iter().map(|x| x.s(key).to_string()).collect()).unwrap_or_default() };
    let names = list("name").join(", ");
    if !s.ok() {
        a.toast(cx, &s.error_or("Couldn't install the app."), Tone::Bad);
    } else if s["opens"] == Value::Bool(false) {
        // Picked up by itself (an App Store download): it's in the library and Start menu now.
        a.toast(cx, &format!("{names} was added to your apps."), Tone::Ok);
    } else {
        a.toast(cx, &format!("{names} is installed and opening."), Tone::Ok);
        let ids = list("id");
        if a.lib.edit.hidden.iter().any(|h| ids.contains(h)) {
            a.lib.edit.hidden.retain(|h| !ids.contains(h));
            folders::save(a, cx);
        }
        a.lib.busy.extend(ids.iter().cloned());
        a.lib.opened += 1;
        a.after(cx, OPENING + a.lib.opened, 8000, move |a, _| for id in &ids { a.lib.busy.remove(id); });
    }
    refresh_apps(cx);
}

// ---------- the runtime's state ----------
pub fn status(s: &State) -> (Tone, String, Option<&'static str>) {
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

fn refresh_apps(cx: &Cx) {
    task(cx, || api::get("/api/apps"), |a, cx, r| {
        a.lib.apps = r.as_ref().and_then(|v| v.as_array()).map(|a| a.iter().map(|x| App {
            id: x.s("id").into(), name: x.s("name").into(), version: x.s("version").into(), arm64: x.b("requires_arm64_translation"),
        }).collect()).unwrap_or_default();
        want_icons(&mut a.lib);
        load_icons(a, cx);
    });
}

/// Answers overlap when rwsmd is slow (macOS booting): only the newest question may write the state,
/// or an older answer arriving late puts back a runtime state or window list that's gone.
pub fn refresh_runtime(a: &mut Window, cx: &Cx) {
    a.lib.runtime_seq += 1;
    let seq = a.lib.runtime_seq;
    task(cx, || Some((api::get("/api/vm/status")?, api::get("/api/setup/progress")?, api::get("/api/windows")?)), move |a, _, r| {
        let s = &mut a.lib;
        if s.runtime_seq != seq { return; }
        let Some((vm, setup, windows)) = r else { s.runtime = "unknown".into(); return };
        s.runtime = vm.s("state").into();
        s.macos = vm.s("macos").into();
        settings::mac_mode_is(&mut a.set, vm.b("desktop_mode"));
        s.unknown_driver = vm.s("graphics_fallback") == "unknown-driver";
        s.setup = Some((setup.b("busy"), setup.s("state").into(), setup.n("percent")));
        s.running = windows.as_array().map(|a| a.iter().map(|w| w.s("title").to_string()).collect()).unwrap_or_default();
        s.memory = (vm.n("working_set_mb"), vm.n("ram_mb"));
    });
}

/// The runtime's disk speed matters more than anything else. Say so once if it's a hard disk.
fn check_storage(cx: &Cx) {
    task(cx, || api::get("/api/system/storage"), |a, cx, s| {
        let drive = s.s("drive").to_string();
        if drive.is_empty() { return; }
        if s.b("slow") && !std::mem::replace(&mut a.lib.slow_disk_said, true) {
            a.toast(cx, &format!("Mac apps are on a hard disk ({drive}), so they'll start slowly. An SSD makes them start in seconds."), Tone::Faint);
        }
        a.lib.storage = s;
    });
}

/// Begins (again, after setup) to follow the service.
pub fn start(a: &mut Window, cx: &Cx) {
    a.lib.folders = folders::load();
    a.lib.system = folders::load_system();
    (a.lib.edit.order, a.lib.edit.hidden) = folders::load_layout();
    fn runtime(a: &mut Window, cx: &Cx) { if a.page != Page::Setup { refresh_runtime(a, cx); a.after(cx, RUNTIME, 2500, runtime); } }
    // App Store apps can register between two looks at the install job.
    fn apps(a: &mut Window, cx: &Cx) { if a.page != Page::Setup { refresh_apps(cx); a.after(cx, APPS, 10000, apps); } }
    runtime(a, cx);
    apps(a, cx);
    poll_install(a, cx);
    load_icons(a, cx);
    check_storage(cx);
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
        assert_eq!(kinds(&s), [What::App, What::App, What::System, What::Suggest(1)]);
        s.install = Some(Install { percent: 5, stage: "".into(), file: "App Store.app".into() });
        assert_eq!(kinds(&s), [What::App, What::App, What::System, What::Installing(5)]);
        assert_eq!(folder_tiles(&s, Which::System).iter().filter(|t| t.what == What::App).count(), 1);
        assert_eq!(folder_tiles(&s, Which::System).len(), 38);
    }

    #[test]
    fn a_folder_holds_its_apps_off_the_shelf() {
        let mut s = State { apps: vec![app("org.x", "X"), app("org.y", "Y"), app("org.z", "Z")], ..Default::default() };
        s.folders = vec![("Work".into(), vec!["org.z".into(), "org.gone".into(), "org.x".into()]), ("Old".into(), vec!["org.gone".into()])];
        let tiles = shelf_tiles(&s);
        assert_eq!(tiles.iter().take(3).map(|t| t.what).collect::<Vec<_>>(), [What::App, What::Mine(0), What::System]);
        assert_eq!((tiles[1].name.as_str(), tiles[1].note.as_str()), ("Work", "2 apps"));
        assert_eq!(folder_tiles(&s, Which::Mine(0)).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["org.z", "org.x"]);
    }

    #[test]
    fn apps_move_in_and_out_of_the_system_folder() {
        let mut s = State { apps: vec![app("org.x", "X"), app("com.apple.Notes", "Notes")], ..Default::default() };
        s.folders = vec![("Work".into(), vec!["org.x".into()])];
        into_system(&mut s, "org.x", true);
        into_system(&mut s, "com.apple.Notes", false);
        assert!(s.folders.is_empty());
        assert_eq!(shelf_tiles(&s)[0].id, "com.apple.Notes");
        let inside = folder_tiles(&s, Which::System);
        assert_eq!((inside.len(), inside[37].id.as_str()), (38, "org.x"));
        // The user's order counts in there too.
        edit::remember(&mut s.edit.order, vec!["org.x".into()]);
        assert_eq!(folder_tiles(&s, Which::System)[0].id, "org.x");
    }

    #[test]
    fn hidden_apps_leave_the_shelf_and_folders() {
        let mut s = State { apps: vec![app("org.x", "X"), app("org.y", "Y")], ..Default::default() };
        s.edit.hidden = ["org.x", "com.apple.Notes", "com.apple.Safari", "org.gone"].map(String::from).to_vec();
        s.edit.order = vec!["system".into(), "org.y".into()];
        assert_eq!(shelf_tiles(&s).iter().map(|t| t.what).collect::<Vec<_>>(), [What::System, What::App, What::Suggest(1)]);
        assert_eq!(folder_tiles(&s, Which::System).len(), 37);
        assert_eq!(folder_tiles(&s, Which::Hidden).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["org.x", "com.apple.Notes", "com.apple.Safari"]);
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
