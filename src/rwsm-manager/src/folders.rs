//! App folders, as in Windows' Start: dragging one app onto another makes one, and a folder opens over
//! the shelf, growing out of its tile. The hidden apps open the same way.
use crate::edit;
use crate::i18n::tr;
use crate::library::{self, Tile, What, TILE};
use crate::{on, App, Cx, Msg, Vx};
use std::time::Duration;
use windows_reactor::*;
use rwsm_runtime::paths;

/// Its name ("" shows as "Folder") and its apps, by id.
pub type Folder = (String, Vec<String>);

/// The open folder's tiles are numbered from here, apart from the shelf's.
pub const INSIDE: usize = 500;

// Timer key.
const ANIMATE: usize = 14;
const GROW: Duration = Duration::from_millis(250);
const FADE: Duration = Duration::from_millis(180);

/// What the user made of the System Apps folder: its name ("" as it comes), the apps put in, and the
/// ones that come with it taken out, both by id.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct System { pub name: String, pub added: Vec<String>, pub removed: Vec<String> }

impl System {
    pub fn title(&self) -> String { if self.name.trim().is_empty() { tr("System Apps") } else { self.name.clone() } }

    /// `comes_with` it: in the folder unless taken out.
    pub fn holds(&self, id: &str, comes_with: bool) -> bool {
        if comes_with { !self.removed.iter().any(|a| a == id) } else { self.added.iter().any(|a| a == id) }
    }

    pub fn put(&mut self, id: &str, inside: bool, comes_with: bool) {
        self.added.retain(|a| a != id);
        self.removed.retain(|a| a != id);
        if inside && !comes_with { self.added.push(id.into()); }
        if !inside && comes_with { self.removed.push(id.into()); }
    }
}

fn file() -> std::path::PathBuf { paths::config(paths::root(), "folders.json") }
fn system_file() -> std::path::PathBuf { paths::config(paths::root(), "system-folder.json") }
fn layout_file() -> std::path::PathBuf { paths::config(paths::root(), "shelf.json") }

/// A file that can't be read is kept aside, not written over.
pub fn load() -> Vec<Folder> {
    let Ok(bytes) = std::fs::read(file()) else { return Vec::new() };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        _ = std::fs::rename(file(), file().with_extension("bad"));
        Vec::new()
    })
}

pub fn load_system() -> System {
    let Ok(bytes) = std::fs::read(system_file()) else { return System::default() };
    let (name, added, removed) = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        _ = std::fs::rename(system_file(), system_file().with_extension("bad"));
        Default::default()
    });
    System { name, added, removed }
}

/// The user's order of the shelf, and the apps they hid.
pub fn load_layout() -> (Vec<String>, Vec<String>) {
    let Ok(bytes) = std::fs::read(layout_file()) else { return Default::default() };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        _ = std::fs::rename(layout_file(), layout_file().with_extension("bad"));
        Default::default()
    })
}

/// Written aside first: a crash halfway must not cost the folders.
fn write(file: std::path::PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
    let new = file.with_extension("new");
    std::fs::create_dir_all(file.parent().unwrap())?;
    std::fs::write(&new, bytes)?;
    std::fs::rename(new, file)
}

pub fn save(a: &mut App, cx: &Cx) {
    let system = &a.lib.system;
    let done = serde_json::to_vec(&a.lib.folders).map_err(Into::into).and_then(|b| write(file(), b))
        .and_then(|_| serde_json::to_vec(&(&system.name, &system.added, &system.removed)).map_err(Into::into).and_then(|b| write(system_file(), b)))
        .and_then(|_| serde_json::to_vec(&(&a.lib.edit.order, &a.lib.edit.hidden)).map_err(Into::into).and_then(|b| write(layout_file(), b)));
    if done.is_err() { a.toast(cx, "Couldn't save the folders.", crate::ui::Tone::Bad); }
}

/// Puts an app in folder `n` (None: in no folder), out of any other. A folder left empty goes.
pub fn put(folders: &mut Vec<Folder>, id: &str, n: Option<usize>) {
    for (i, f) in folders.iter_mut().enumerate() {
        if Some(i) != n { f.1.retain(|a| a != id); }
        else if !f.1.iter().any(|a| a == id) { f.1.push(id.into()); }
    }
    folders.retain(|f| !f.1.is_empty());
}

pub fn create(folders: &mut Vec<Folder>, ids: &[&str]) {
    folders.push(Default::default());
    for id in ids { put(folders, id, Some(folders.len() - 1)); }
}

/// The folder goes; its apps are back on the shelf.
pub fn delete(a: &mut App, cx: &Cx, n: usize) {
    if n >= a.lib.folders.len() { return; }
    a.lib.folders.remove(n);
    save(a, cx);
}

/// Moves an app within the open folder, as its tiles are numbered.
pub fn move_inside(a: &mut App, cx: &Cx, from: usize, to: usize) {
    let Some(which) = a.lib.open.as_ref().map(|o| o.which) else { return };
    let order = edit::moved(library::folder_tiles(&a.lib, which).into_iter().map(|t| vec![t.id]).collect(), from, to);
    match which {
        Which::Mine(n) => if let Some(f) = a.lib.folders.get_mut(n) { edit::sort(&order, &mut f.1, |id| vec![id.clone()]) },
        Which::System => edit::remember(&mut a.lib.edit.order, order),
        Which::Hidden => return,
    }
    save(a, cx);
}

pub fn name(folder: &Folder) -> String { if folder.0.trim().is_empty() { tr("Folder") } else { folder.0.clone() } }

// ---------- opening and closing ----------
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Which { System, Mine(usize), Hidden }

pub struct Open {
    pub which: Which,
    /// Full size. Not yet while it opens, and no longer while it closes.
    shown: bool,
    /// Where its tile is, seen from the middle of the panel.
    from: (f64, f64),
    tile: usize,
}

/// `at` is where the mouse pressed; the keyboard has none, so the tile's place is worked out.
pub fn open(a: &mut App, cx: &Cx, which: Which, tile: usize, at: Option<(f64, f64)>) {
    let cols = library::columns(a.width);
    // The title bar, the header and the "Apps" line are about 200 high.
    let at = at.unwrap_or(((tile % cols) as f64 * TILE.0 + 24.0 + TILE.0 / 2.0, (tile / cols) as f64 * TILE.1 + 200.0 + TILE.1 / 2.0));
    let from = (at.0 - a.width / 2.0, at.1 - (a.height + 48.0) / 2.0);
    a.lib.open = Some(Open { which, shown: false, from, tile });
    // Once it's on screen small, growing it is animated.
    a.after(cx, ANIMATE, 30, |a, cx| {
        if let Some(o) = &mut a.lib.open { o.shown = true; }
        a.focus_page(cx, |a| a.lib.tile(INSIDE));
    });
}

pub fn close(a: &mut App, cx: &Cx) {
    let Some(o) = &mut a.lib.open else { return };
    let tile = o.tile;
    o.shown = false;
    let hidden = o.which == Which::Hidden;
    a.after(cx, ANIMATE, GROW.as_millis() as u64, move |a, cx| {
        a.lib.open = None;
        a.focus_page(cx, move |a| if hidden { a.lib.hidden_button.clone() } else { a.lib.tile(tile) });
    });
}

/// The dimmed shelf and the open folder's panel, over the page.
pub fn overlay(a: &App, cx: &mut Vx) -> Vec<KeyedView> {
    let Some(o) = &a.lib.open else { return Vec::new() };
    let (which, shown) = (o.which, o.shown);
    let tiles = library::folder_tiles(&a.lib, which);
    let cols = tiles.len().clamp(3, 5);
    // A folder's name is changed in edit mode.
    let heading = |text: String| -> View { TextBlock::new().text(text).font_size(18.0).font_weight(FontWeight::SEMI_BOLD).horizontal_alignment(HorizontalAlignment::Center).into() };
    let field = |hint: &str, now: &str| TextBox::new().automation_name(tr("Folder name")).placeholder_text(tr(hint)).text(now).width(280.0).horizontal_alignment(HorizontalAlignment::Center);
    let editing = a.lib.edit.on;
    let title: View = match which {
        Which::System if editing => field("System Apps", &a.lib.system.name)
            .on_text_changed(cx.callback(|v: std::rc::Rc<str>| {
                let v = v.to_string();
                Msg::new(move |a, c| if a.lib.system.name != v { a.lib.system.name = v; save(a, c); })
            })).into(),
        Which::System => heading(a.lib.system.title()),
        Which::Mine(n) => {
            let Some(folder) = a.lib.folders.get(n) else { return Vec::new() };
            if !editing { heading(name(folder)) } else {
                field("Folder", &folder.0)
                    .on_text_changed(cx.callback(move |v: std::rc::Rc<str>| {
                        let v = v.to_string();
                        Msg::new(move |a, c| if a.lib.folders.get(n).is_some_and(|f| f.0 != v) { a.lib.folders[n].0 = v; save(a, c); })
                    })).into()
            }
        }
        Which::Hidden => heading(tr("Hidden apps")),
    };
    let grid: View = if tiles.is_empty() {
        crate::ui::soft("No hidden apps").horizontal_alignment(HorizontalAlignment::Center).margin(Thickness::new(16.0, 24.0, 16.0, 40.0)).into()
    } else {
        library::tiles(a, cx, tiles, INSIDE, cols)
    };
    let scale = if shown { 1.0 } else { 0.3 };
    let (x, y) = if shown { (0.0, 0.0) } else { o.from };
    let opacity = if shown { 1.0 } else { 0.0 };
    let outside = cx.sender();
    let scrim = Border::new().background(Color::argb(110, 0, 0, 0)).opacity(opacity).opacity_transition(FADE)
        .on_pointer_pressed(RoutedCallback::new(move |_: PointerEventInfo| outside.send(Msg::new(close))));
    let panel = Border::new().background(ThemeBrush::SolidBackground).border_brush(ThemeBrush::CardStroke).border_thickness(1.0).corner_radius(12.0)
        .width(cols as f64 * TILE.0 + 34.0).horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center)
        .opacity(opacity).opacity_transition(FADE).scale(scale, scale).scale_transition(GROW).translation(x, y).translation_transition(GROW)
        .content(crate::ui::column(8.0, vec![
            Grid::new().margin(Thickness::new(16.0, 16.0, 16.0, 0.0)).children((
                title,
                Button::new().style(ButtonStyle::Subtle).horizontal_alignment(HorizontalAlignment::Right).content(FontIcon::new().glyph("\u{E711}").font_size(12.0))
                    .automation_name(tr("Close")).on_click(on(cx, close)).tooltip(tr("Close")),
            )).into(),
            ScrollViewer::new().max_height((a.height - 200.0).max(TILE.1 * 2.0)).content(grid).into(),
        ]));
    vec![keyed("scrim", scrim), keyed("folder", panel)]
}

// ---------- dragging ----------
/// The mouse is down on a tile.
pub struct Press {
    n: usize,
    tile: Tile,
    /// In the window, and within the tile.
    at: (f64, f64),
    local: (f64, f64),
    now: (f64, f64),
    /// Far enough to be a drag, not a click.
    moved: bool,
}

/// The tile under the mouse, which is at `over` from the corner of tile `from`.
fn drop_target(from: usize, cols: usize, count: usize, over: (f64, f64)) -> Option<usize> {
    let col = (from % cols) as f64 + (over.0 / TILE.0).floor();
    let row = (from / cols) as f64 + (over.1 / TILE.1).floor();
    if col < 0.0 || row < 0.0 || col >= cols as f64 { return None; }
    Some(row as usize * cols + col as usize).filter(|n| *n < count && *n != from)
}

/// The first number and the width of the grid that tile `n` is in, one of `count` tiles.
fn grid(a: &App, n: usize, count: usize) -> (usize, usize) {
    if n < INSIDE { (0, library::columns(a.width)) } else { (INSIDE, count.clamp(3, 5)) }
}

fn target(a: &App, p: &Press, count: usize) -> Option<usize> {
    if !p.moved { return None; }
    // The tile is 4 wider on each side than what takes the mouse.
    let over = (p.now.0 - p.at.0 + p.local.0 + 4.0, p.now.1 - p.at.1 + p.local.1 + 4.0);
    let (base, cols) = grid(a, p.n, count);
    drop_target(p.n - base, cols, count, over).map(|t| base + t)
}

/// Where the nth tile is drawn: moved by how much, how solid, and whether it slides there. The dragged
/// one follows the mouse; in edit mode the others in its grid make room. For the tile's outer frame: its
/// button clips what's inside it.
pub fn placement(a: &App, n: usize, count: usize) -> ((f64, f64), f64, bool) {
    let (base, cols) = grid(a, n, count);
    let room = |from: usize, to: usize| edit::offset(n - base, edit::slot(n - base, from - base, to - base), cols);
    let with = |other: usize| (other >= INSIDE) == (n >= INSIDE);
    if let Some(p) = a.lib.press.as_ref().filter(|p| p.moved) {
        if p.n == n { return ((p.now.0 - p.at.0, p.now.1 - p.at.1), 0.7, false); }
        if a.lib.edit.on && with(p.n) { return (room(p.n, target(a, p, count).unwrap_or(p.n)), 1.0, true); }
    }
    match a.lib.edit.settle { Some((from, to)) if with(from) => (room(from, to), 1.0, true), _ => ((0.0, 0.0), 1.0, false) }
}

/// A tile's content, which takes the mouse from its button: a click still opens, a drag moves the
/// app onto another app (a new folder) or onto a folder. The keyboard uses the button and the menu.
pub fn draggable(a: &App, cx: &Vx, n: usize, t: &Tile, content: View) -> View {
    let press = a.lib.press.as_ref();
    let editing = a.lib.edit.on;
    let lit = press.is_some_and(|p| p.n == n || !editing && matches!(t.what, What::App | What::Mine(_) | What::System) && target(a, p, n + 1) == Some(n));
    let (down, moved, up, tile) = (cx.sender(), cx.sender(), cx.sender(), t.clone());
    Border::new().width(TILE.0 - 8.0).height(TILE.1 - 8.0).corner_radius(4.0)
        .background(if lit { Brush::from(ThemeBrush::CardBackground) } else { Brush::from(Color::transparent()) })
        .capture_pointer_on_press(true)
        .on_pointer_pressed(RoutedCallback::new(move |i: PointerEventInfo| {
            let tile = tile.clone();
            i.is_left_button_pressed && down.send(Msg::new(move |a, _| {
                let at = (i.window_x, i.window_y);
                a.lib.press = Some(Press { n, tile, at, local: (i.x, i.y), now: at, moved: false });
            }))
        }))
        .on_pointer_moved(RoutedCallback::new(move |i: PointerEventInfo| {
            i.is_left_button_pressed && moved.send(Msg::new(move |a, _| if let Some(p) = &mut a.lib.press {
                p.now = (i.window_x, i.window_y);
                p.moved |= (a.lib.edit.on || p.tile.what == What::App) && (p.now.0 - p.at.0).hypot(p.now.1 - p.at.1) > 8.0;
            }))
        }))
        .on_pointer_released(RoutedCallback::new(move |_: PointerEventInfo| { _ = up.send(Msg::new(release)); false }))
        .on_pointer_capture_lost(on(cx, |a, _| a.lib.press = None))
        .content(content)
        .into()
}

fn release(a: &mut App, cx: &Cx) {
    let Some(p) = a.lib.press.take() else { return };
    if !p.moved { library::activate(a, cx, p.tile, p.n, Some(p.at)); return; }
    if p.n >= INSIDE {
        let Some(which) = a.lib.open.as_ref().map(|o| o.which) else { return };
        if let Some(to) = target(a, &p, library::folder_tiles(&a.lib, which).len()) { edit::drop_tile(a, cx, p.n, to); }
        return;
    }
    let mut tiles = library::shelf_tiles(&a.lib);
    if a.lib.edit.on {
        if let Some(to) = target(a, &p, tiles.len()) { edit::drop_tile(a, cx, p.n, to); }
        return;
    }
    let Some(onto) = target(a, &p, tiles.len()).map(|n| tiles.swap_remove(n)) else { return };
    match onto.what {
        What::App => create(&mut a.lib.folders, &[&onto.id, &p.tile.id]),
        What::Mine(n) => put(&mut a.lib.folders, &p.tile.id, Some(n)),
        What::System => library::into_system(&mut a.lib, &p.tile.id, true),
        _ => return,
    }
    save(a, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_is_in_one_folder_and_empty_folders_go() {
        let mut f = Vec::new();
        create(&mut f, &["a", "b"]);
        create(&mut f, &["c"]);
        assert_eq!(f, [("".into(), vec!["a".into(), "b".into()]), ("".into(), vec!["c".into()])]);
        put(&mut f, "c", Some(0));
        assert_eq!(f, [("".into(), vec!["a".into(), "b".into(), "c".into()])]);
        for id in ["a", "b", "c"] { put(&mut f, id, None); }
        assert!(f.is_empty());
        create(&mut f, &["a", "b"]);
        create(&mut f, &["a"]);
        assert_eq!(f, [("".into(), vec!["b".into()]), ("".into(), vec!["a".into()])]);
    }

    #[test]
    fn the_system_folder_can_be_changed() {
        let mut s = System::default();
        assert!(s.holds("com.apple.Notes", true) && !s.holds("org.x", false));
        s.put("com.apple.Notes", false, true);
        s.put("org.x", true, false);
        assert!(!s.holds("com.apple.Notes", true) && s.holds("org.x", false));
        s.put("com.apple.Notes", true, true);
        s.put("org.x", false, false);
        assert_eq!(s, System::default());
    }

    #[test]
    fn a_drop_finds_the_tile_under_the_mouse() {
        let (w, h) = TILE;
        assert_eq!(drop_target(0, 4, 6, (w + 5.0, 5.0)), Some(1));
        assert_eq!(drop_target(1, 4, 6, (-5.0, 5.0)), Some(0));
        assert_eq!(drop_target(1, 4, 6, (5.0, h + 5.0)), Some(5));
        assert_eq!(drop_target(1, 4, 6, (5.0, 5.0)), None);              // itself
        assert_eq!(drop_target(3, 4, 6, (w + 5.0, 5.0)), None);          // past the row's end
        assert_eq!(drop_target(0, 4, 6, (-5.0, 5.0)), None);
        assert_eq!(drop_target(2, 4, 6, (5.0, h + 5.0)), None);          // past the last tile
    }
}
