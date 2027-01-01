//! The library's edit mode, as on an iPhone: tiles wiggle, are dragged into another order and can be
//! hidden. And the bounce, as in the Mac's Dock, of an app that's opening.
use crate::library::TILE;
use crate::{folders, App, Cx};
use std::time::Duration;
use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};

/// How long tiles take to make room.
pub const SLIDE: Duration = Duration::from_millis(220);
const TILT: f64 = 1.4;   // degrees
pub const HOP: f64 = 16.0;

// Timer key.
const SETTLE: usize = 17;

#[derive(Default)]
pub struct State {
    pub on: bool,
    /// The shelf as the user arranged it: app ids and "system". What isn't named comes after.
    pub order: Vec<String>,
    pub hidden: Vec<String>,
    /// Windows' "Animation effects" setting, as last looked at.
    pub animate: bool,
    /// Where a tile was just dropped from and to, until the order says so too.
    pub settle: Option<(usize, usize)>,
}

/// Windows' "Animation effects" setting.
pub fn animations() -> bool {
    let mut on = 1i32;
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut _ as _, 0) };
    on != 0
}

pub fn toggle(a: &mut App, _: &Cx) {
    a.lib.edit.on = !a.lib.edit.on;
    a.lib.edit.animate = animations();
    a.lib.press = None;
}

/// How the tile known by `key` wiggles: how far and which way first, and its pace (0..1). Both stay
/// with the tile when it moves, so its swing goes on.
pub fn swing(s: &State, key: &str) -> (f64, f64) {
    if !(s.on && s.animate) { return (0.0, 0.0); }
    let hash = key.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    (if hash % 2 == 0 { TILT } else { -TILT }, (hash / 2 % 7) as f64 / 6.0)
}

/// The place tile `i` is shown in while tile `from` is at `to`.
pub fn slot(i: usize, from: usize, to: usize) -> usize {
    if i == from { to }
    else if i > from && i <= to { i - 1 }
    else if i >= to && i < from { i + 1 }
    else { i }
}

/// How far place `to` is from place `from`, in a grid `cols` wide.
pub fn offset(from: usize, to: usize, cols: usize) -> (f64, f64) {
    let at = |n: usize| ((n % cols) as f64 * TILE.0, (n / cols) as f64 * TILE.1);
    (at(to).0 - at(from).0, at(to).1 - at(from).1)
}

/// The order after tile `from` moved to `to`; `keys` are the names of each tile, in the order shown.
pub fn moved(mut keys: Vec<Vec<String>>, from: usize, to: usize) -> Vec<String> {
    if from < keys.len() && to < keys.len() { let k = keys.remove(from); keys.insert(to, k); }
    keys.into_iter().flatten().collect()
}

/// A tile with several names (a folder) goes where its first one is.
pub fn sort<T>(order: &[String], tiles: &mut [T], keys: impl Fn(&T) -> Vec<String>) {
    tiles.sort_by_cached_key(|t| keys(t).iter().filter_map(|k| order.iter().position(|o| o == k)).min().unwrap_or(usize::MAX));
}

/// The dropped tile glides into its place first; only then does the order change, so nothing jumps.
pub fn drop_tile(a: &mut App, cx: &Cx, from: usize, to: usize) {
    a.lib.edit.settle = Some((from, to));
    a.after(cx, SETTLE, SLIDE.as_millis() as u64, |a, cx| {
        if let Some((from, to)) = a.lib.edit.settle.take() {
            if from >= folders::INSIDE { folders::move_inside(a, cx, from - folders::INSIDE, to - folders::INSIDE); }
            else { move_tile(a, cx, from, to); }
        }
    });
}

/// `new` in that order; what it doesn't name, such as the apps in the System Apps folder, keeps its own.
pub fn remember(order: &mut Vec<String>, new: Vec<String>) {
    order.retain(|k| !new.contains(k));
    let rest = std::mem::replace(order, new);
    order.extend(rest);
}

pub fn move_tile(a: &mut App, cx: &Cx, from: usize, to: usize) {
    let new = moved(crate::library::shelf_keys(&a.lib), from, to);
    remember(&mut a.lib.edit.order, new);
    folders::save(a, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(keys: &[&str]) -> Vec<String> { keys.iter().map(|k| k.to_string()).collect() }

    #[test]
    fn tiles_make_room_for_the_dragged_one() {
        assert_eq!((0..5).map(|i| slot(i, 1, 3)).collect::<Vec<_>>(), [0, 3, 1, 2, 4]);
        assert_eq!((0..5).map(|i| slot(i, 3, 1)).collect::<Vec<_>>(), [0, 2, 3, 1, 4]);
        assert_eq!((0..3).map(|i| slot(i, 1, 1)).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(offset(3, 4, 4), (-3.0 * TILE.0, TILE.1));
    }

    #[test]
    fn the_shelf_keeps_the_users_order() {
        let order = moved(vec![names(&["a"]), names(&["b", "c"]), names(&["system"])], 2, 0);
        assert_eq!(order, names(&["system", "a", "b", "c"]));
        // A folder is where its first app was; what's new comes last.
        let mut tiles = vec!["new", "a", "cd", "system"];
        sort(&order, &mut tiles, |t| if *t == "cd" { names(&["d", "c"]) } else { names(&[t]) });
        assert_eq!(tiles, ["system", "a", "cd", "new"]);
        let mut order = names(&["x", "a", "b"]);
        remember(&mut order, names(&["b", "a"]));
        assert_eq!(order, names(&["b", "a", "x"]));
    }
}
