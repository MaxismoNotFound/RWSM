//! Moves and sizes Mac windows. macOS lets no other program do that without the Accessibility permission,
//! so the pointer drags their edges as a person would. Also fullscreen: RWSM's own, in which the Mac window
//! fills macOS's screen and the Windows window the monitor, never a macOS Space.
use super::actions::{absolute, CLICK_DOWN, CLICK_UP};
use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT};

/// Where a Mac window should be, and its Windows window's place then (None: where it is).
#[derive(Clone, PartialEq)]
pub(super) struct Place { wid: u32, to: Rect, host: Option<(i32, i32)> }

/// The user drags an edge (WMSZ_*) of a window that was `from` in macOS, by this much so far.
pub(super) struct Pull {
    pub wid: u32,
    edge: u32,
    from: Rect,
    by: (i32, i32),
    /// The user let go; macOS's button goes down or is; and it is up again.
    done: bool,
    held: bool,
    released: bool,
    /// Tells this drag from the next one.
    started: u64,
}

impl Pull {
    /// The window's place if the app takes any size.
    pub fn wanted(&self) -> Rect {
        let ([left, top, right, bottom], (dx, dy), r) = (sides(self.edge), self.by, self.from);
        let along = |low: bool, high: bool, by: i32| if low { (by, -by) } else if high { (0, by) } else { (0, 0) };
        let ((x, w), (y, h)) = (along(left, right, dx), along(top, bottom, dy));
        Rect { x: r.x + x, y: r.y + y, w: r.w + w, h: r.h + h }
    }
}

/// A window's place before fullscreen, in macOS and on Windows.
pub(super) struct Before { at: Rect, host: (i32, i32) }

/// Left, top, right, bottom.
fn edges(r: Rect) -> [i32; 4] { [r.x, r.y, r.x + r.w, r.y + r.h] }

/// Whether an edge or corner (WMSZ_*) has the left, top, right, bottom side in it.
fn sides(edge: u32) -> [bool; 4] {
    [[WMSZ_LEFT, WMSZ_TOPLEFT, WMSZ_BOTTOMLEFT], [WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT],
     [WMSZ_RIGHT, WMSZ_TOPRIGHT, WMSZ_BOTTOMRIGHT], [WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT]].map(|s| s.contains(&edge))
}

fn same_size(a: Rect, b: Rect) -> bool { (a.w - b.w).abs() <= 4 && (a.h - b.h).abs() <= 4 }

/// Where the pointer takes hold of a window's edge or corner: 1 point inside, and further in at the round
/// corners, whose tip lies outside the window.
fn grip(edge: u32, r: Rect) -> Option<(i32, i32)> {
    let [left, top, right, bottom] = sides(edge);
    if !(left || right || top || bottom) { return None; }
    let inset = if (left || right) && (top || bottom) { 7.min(r.w / 4).min(r.h / 4) } else { 0 };
    let along = |low: bool, high: bool, from: i32, size: i32| if low { from + inset } else if high { from + size - 1 - inset } else { from + size / 2 };
    Some((along(left, right, r.x, r.w), along(top, bottom, r.y, r.h)))
}

/// Whether one of two windows reaches the other, or its shadow does: the largest one macOS draws.
pub(super) fn touch(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w + 56 && b.x < a.x + a.w + 56 && a.y < b.y + b.h + 76 && b.y < a.y + a.h + 76
}

/// The strip of the large desktop below its menu bar that the menus there open in, in points. Windows get a place in it last.
pub(super) const MENUS: i32 = 680;

/// A place for a window of this size on the large desktop that no other one reaches.
fn free_place((w, h): (i32, i32), others: &[Rect], (sw, sh): (i32, i32), top: i32) -> Option<(i32, i32)> {
    let below_menus = top + MENUS;
    let (mut xs, mut ys): (Vec<i32>, Vec<i32>) = (others.iter().map(|o| o.x + o.w + 56).collect(), others.iter().map(|o| o.y + o.h + 76).collect());
    (xs.push(8), ys.extend([below_menus, top]));
    (xs.sort(), ys.sort_by_key(|&y| (y < below_menus, y)));
    ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y)))
        .find(|&(x, y)| x >= 0 && y >= top && x + w <= sw && y + h <= sh && !others.iter().any(|&o| touch(Rect { x, y, w, h }, o)))
}

impl State {
    /// The windows macOS has, without RWSM's menu bar.
    pub(super) fn real(&self) -> impl Iterator<Item = &Win> + Clone { self.wins.values().filter(|w| w.wid != BAR) }

    /// The Windows window of this Mac window is at this place.
    pub(super) fn put(&mut self, wid: u32, host: (i32, i32)) {
        let Some(w) = self.wins.get_mut(&wid) else { return };
        let offset = (host.0 - w.at.x, host.1 - w.at.y);
        w.offset = Some(offset);
        self.offsets.insert(w.pid, offset);
    }

    /// The nearest place of this size, or the largest there is, on macOS's screen below its menu bar.
    fn on_screen(&self, r: Rect) -> Rect {
        let ((sw, sh), top) = (self.screen, self.bar.height());
        let (w, h) = (r.w.clamp(40, sw), r.h.clamp(40, sh - top));
        Rect { x: r.x.clamp(0, sw - w), y: r.y.clamp(top, sh - h), w, h }
    }

    /// RWSM itself has macOS's pointer. A move of the user's in between, over another window once the edge is
    /// let go, made the press land there: that window came forward, and the drag did nothing.
    pub(super) fn steering(&self) -> bool { self.placed.is_some() || self.pull.as_ref().is_some_and(|p| p.held && !p.released) }

    fn free(&self, w: &Win, (x, y): (i32, i32)) -> bool {
        x >= 0 && y >= 0 && x < self.screen.0 && y < self.screen.1 && !covered(self.real(), w.z, x, y)
    }

    /// Where the pointer can take hold of this edge or corner now.
    fn hold(&self, w: &Win, edge: u32) -> Option<(i32, i32)> {
        grip(edge, w.at).filter(|&at| self.free(w, at)).or_else(|| match sides(edge) {
            s if s.iter().filter(|&&s| s).count() == 1 => self.free_on_edge(w, s.iter().position(|&s| s)?),
            _ => None,
        })
    }

    /// A point of this edge that no other window covers, from its middle outwards, clear of the corners.
    fn free_on_edge(&self, w: &Win, edge: usize) -> Option<(i32, i32)> {
        let [l, t, r, b] = edges(w.at);
        let fixed = [l, t, r - 1, b - 1][edge];
        let (from, to) = if edge % 2 == 0 { (t, b) } else { (l, r) };
        (0..=(to - from) / 2 - 30).step_by(12).flat_map(|d| [(from + to) / 2 - d, (from + to) / 2 + d])
            .map(|c| if edge % 2 == 0 { (fixed, c) } else { (c, fixed) })
            .find(|&at| self.free(w, at))
    }
}

impl Streamer {
    /// Where a window is on Windows.
    fn host(&self, st: &mut State, w: &Win) -> (i32, i32) { let (x, y) = self.offset(st, w.wid); (w.at.x + x, w.at.y + y) }

    /// The user drags a window's edge on Windows: the pointer in macOS takes the Mac window's edge along,
    /// so the app's own smallest and fixed sizes count.
    pub(super) fn pull_edge(&self, w: &Win, edge: u32, by: (i32, i32), done: bool) {
        if !w.is_app() || w.wid == DESKTOP { return; }
        let st = &mut *self.state();
        if let Some(p) = st.pull.as_mut().filter(|p| p.wid == w.wid && p.edge == edge && !p.done) { (p.by, p.done) = (by, done); return; }
        // Not for a click: two on an edge would make macOS stretch the window.
        if done || by.0.abs().max(by.1.abs()) < 2 || st.pull.as_ref().is_some_and(|p| !p.released) { return; }
        let (wid, started) = (w.wid, win::ticks());
        st.pull = Some(Pull { wid, edge, from: w.at, by, done, held: false, released: false, started });
        self.background(move |s| s.follow_edge(wid, edge, started));
    }

    fn follow_edge(&self, wid: u32, edge: u32, started: u64) {
        let [left, top, right, bottom] = sides(edge);
        let mine = |st: &State| st.pull.as_ref().is_some_and(|p| p.started == started);
        let mut hold = None;
        for _ in 0..50 {
            let w = {
                let st = &mut *self.state();
                let Some(w) = st.wins.get(&wid).cloned() else { break };
                if st.placed.is_none() {
                    hold = st.hold(&w, edge);
                    if hold.is_some() { if let Some(p) = &mut st.pull { (p.from, p.held) = (w.at, true); } break; }
                }
                w
            };
            // Under another window: in front first. Outside macOS's screen: only `place` below can help.
            let Some(at) = grip(edge, w.at) else { break };
            if self.state().placed.is_none() {
                if !covered(self.state().real(), w.z, at.0, at.1) { break; }
                self.bring_forward(&w, Some(at));
            }
            ms(20);
        }
        if let Some(from) = hold {
            self.press((from.0 + right as i32 - left as i32, from.1 + bottom as i32 - top as i32), from);
            let mut last = from;
            loop {
                let (screen, by, done) = {
                    let st = self.state();
                    let p = st.pull.as_ref().filter(|_| self.running() && st.wins.contains_key(&wid));
                    p.map_or((st.screen, None, true), |p| (st.screen, Some(p.by), p.done))
                };
                let to = by.map_or(last, |by| (from.0 + if left || right { by.0 } else { 0 }, from.1 + if top || bottom { by.1 } else { 0 }));
                if to != last { self.send(&[absolute(screen, to)]); last = to; }
                if done { break; }
                ms(8);
            }
            ms(30);
            self.send(&[CLICK_UP]);
        }
        // A drag that can't begin still tells the size the user wants.
        while hold.is_none() && self.running() && { let st = self.state(); st.wins.contains_key(&wid) && st.pull.as_ref().is_some_and(|p| !p.done) } { ms(20); }
        let released = win::ticks();
        if let Some(p) = &mut self.state().pull { p.released = true; }
        for _ in 0..20 {
            ms(50);
            let st = self.state();
            if !mine(&st) { return; }   // the next drag has begun
            if since(released) >= 200 && st.wins.get(&wid).is_none_or(|w| since(w.changed) >= 200) { break; }
        }
        let place = {
            let st = &mut *self.state();
            if !mine(st) { return; }
            let Some(wanted) = st.pull.take().map(|p| p.wanted()) else { return };
            let Some(w) = st.wins.get(&wid).cloned() else { return };
            // The pointer ends at macOS's screen edge, where the Windows desktop may go on: the Mac window
            // moves to make room.
            let to = st.on_screen(wanted);
            if same_size(w.at, to) || hold.is_some() && to == wanted { None } else {
                let (x, y) = self.offset(st, wid);
                Some(Place { wid, to, host: Some((wanted.x + x, wanted.y + y)) })
            }
        };
        self.wake_capture();
        if let Some(place) = place { self.place(place); }
    }

    /// Windows gave the window another size itself (Snap, Maximize): the Mac window takes it, inside
    /// macOS's screen, and the Windows window stays where it is.
    pub(super) fn take_size(&self, w: &Win, width: i32, height: i32) {
        let wanted = Rect { w: width, h: height, ..w.at };
        if !w.is_app() || width < 40 || height < 40 || same_size(wanted, w.at) { return; }
        let to = {
            let st = self.state();
            if st.pull.is_some() || st.fullscreen.contains_key(&w.wid) { return; }
            st.on_screen(wanted)
        };
        self.place(Place { wid: w.wid, to, host: None });
    }

    /// RWSM's fullscreen (the green button, F11) began or ended. The Mac window fills macOS's screen below
    /// its menu bar, so the app's menus and sheets open where the monitor shows them.
    pub(super) fn set_fullscreen(&self, w: &Win, on: bool) {
        let place = if on {
            let k = self.compositor.scale();
            let rect = self.compositor.screen_rect(BASE | w.wid as u64);
            let st = &mut *self.state();
            if st.fullscreen.contains_key(&w.wid) { return; }
            // Still on its way back from the last time: where it goes, not where it is now.
            let before = match st.placing.get(&w.wid) {
                Some(&Place { to, host: Some(host), .. }) => Before { at: to, host },
                _ => Before { at: w.at, host: self.host(st, w) },
            };
            st.fullscreen.insert(w.wid, before);
            let top = st.bar.height();
            let host = rect.map_or((0, 0), |r| ((r.left as f32 / k).round() as i32, (r.top as f32 / k).round() as i32));
            // On the large desktop the size of the monitor that the Windows window fills already.
            let to = match rect.filter(|_| st.large) {
                Some(r) => st.on_screen(Rect { w: ((r.right - r.left) as f32 / k).round() as i32, h: ((r.bottom - r.top) as f32 / k).round() as i32, ..w.at }),
                None => Rect { x: 0, y: top, w: st.screen.0, h: st.screen.1 - top },
            };
            Place { wid: w.wid, to, host: Some(host) }
        } else {
            let st = &mut *self.state();
            let Some(before) = st.fullscreen.remove(&w.wid) else { return };
            // On the large desktop another window may be in its old place by now.
            let to = if st.large { st.on_screen(Rect { x: w.at.x, y: w.at.y, ..before.at }) } else { before.at };
            Place { wid: w.wid, to, host: Some(before.host) }
        };
        self.place(place);
    }

    fn place(&self, place: Place) {
        let st = &mut *self.state();
        st.placing.insert(place.wid, place);
        if std::mem::replace(&mut st.place_busy, true) { return; }
        self.background(|s| { let mut mine = false; loop {
            ms(150);   // Windows sends several sizes in a row (Snap animates): only the last counts
            let next = {
                let st = &mut *s.state();
                if !s.running() { st.placing.clear(); }
                let Some(next) = st.placing.values().next().cloned() else { st.place_busy = false; return };
                next
            };
            mine = s.drag_to(&next, mine);
            let st = &mut *s.state();
            if st.placing.get(&next.wid) == Some(&next) { st.placing.remove(&next.wid); }
        } });
    }

    /// RWSM has moved or sized a Mac window: wherever macOS let it go, the Windows window is here and takes
    /// the size the app has.
    fn settle(&self, wid: u32, host: (i32, i32)) {
        let st = &mut *self.state();
        st.placed = None;
        st.put(wid, host);
        if let Some(w) = st.wins.get_mut(&wid) { w.changed = 0; }   // it is still: its picture at once
        self.sync(st, wid);
        self.wake_capture();
    }

    /// `mine`: the last one stopped halfway for this one. True: this one did, for the next.
    fn drag_to(&self, p: &Place, mine: bool) -> bool {
        for i in 0.. {
            if mine || self.state().placed.is_none() && lock(&self.held).buttons == 0 { break; }
            if i == 40 { return false; }
            ms(50);
        }
        let host = {
            let st = &mut *self.state();
            let Some(w) = st.wins.get(&p.wid).filter(|_| st.pull.is_none()).cloned() else {
                if mine { st.placed = None; }
                return false;
            };
            st.placed = Some(p.wid);
            p.host.unwrap_or_else(|| self.host(st, &w))
        };
        self.drag_edges(p);
        self.last_press.store(win::ticks(), Relaxed);
        if self.outdated(p) { return true; }
        self.settle(p.wid, host);
        false
    }

    /// The user left fullscreen, or went into it again, before the window was there.
    fn outdated(&self, p: &Place) -> bool { self.state().placing.get(&p.wid).is_some_and(|new| new != p && new.host.is_some()) }

    fn drag_edges(&self, p: &Place) {
        let current = || if self.outdated(p) { None } else { self.state().wins.get(&p.wid).cloned() };
        // Only by the edges: in apps with one toolbar the title bar's middle is a search field or a button,
        // and a press on a round corner's tip moves the window. First those that make it larger, so the
        // app's smallest size is never hit on the way.
        for grow in [true, false] {
            for edge in 0..4 {
                let Some(w) = current() else { return };
                let (free, (sw, sh)) = { let st = self.state(); (st.free_on_edge(&w, edge), st.screen) };
                let to = edges(p.to)[edge].min([i32::MAX, i32::MAX, sw, sh][edge]);
                let away = to - edges(w.at)[edge];
                let outward = if edge < 2 { away < 0 } else { away > 0 };
                if away.abs() <= [0, 0, 2, 2][edge] || outward != grow { continue; }
                let Some(from) = free else { continue };
                self.drag_from(from, if edge % 2 == 0 { (from.0 + away, from.1) } else { (from.0, from.1 + away) });
                for _ in 0..30 {
                    ms(50);
                    let Some(w) = current() else { return };
                    if (edges(w.at)[edge] - to).abs() <= 2 { break; }
                }
            }
        }
    }

    /// Presses the button here, coming from this point beside it. The pointer rests before the press: right
    /// after a jump the press landed where the last drag had ended.
    fn press(&self, beside: (i32, i32), at: (i32, i32)) {
        let screen = self.state().screen;
        self.send(&[absolute(screen, beside)]);
        ms(80);
        self.send(&[absolute(screen, at)]);
        ms(60);
        self.send(&[CLICK_DOWN]);
        ms(30);
    }

    fn drag_from(&self, from: (i32, i32), to: (i32, i32)) {
        let screen = self.state().screen;
        let go = |x: i32, y: i32| self.send(&[absolute(screen, (x, y))]);
        self.press((from.0 + (from.0 - to.0).signum(), from.1 + (from.1 - to.1).signum()), from);
        for step in 1..=8 {
            ms(16);
            go(from.0 + (to.0 - from.0) * step / 8, from.1 + (to.1 - from.1) * step / 8);
        }
        ms(60);
        self.send(&[CLICK_UP]);
        ms(60);
    }

    /// Moves windows whose lower part lies below macOS's screen up, so that all of them can be shown. Their
    /// Windows windows stay.
    pub(super) fn fit_windows(&self) {
        // Not while the user is at it: this uses the same pointer.
        if since(self.last_input.load(Relaxed)) < 1500 { return; }
        let st = &mut *self.state();
        if lock(&self.held).buttons != 0 || st.pull.is_some() || st.placed.is_some() { return; }
        let ((sw, sh), top) = (st.screen, st.bar.height());
        st.fitted.retain(|wid| st.wins.contains_key(wid));
        let low: Vec<Win> = st.real().filter(|w| {
            w.layer == 0 && w.wid != DESKTOP && !st.fitted.contains(&w.wid) && since(w.changed) >= 800
                && w.at.h <= sh - top && w.at.w <= sw && w.at.y + w.at.h > sh
                && !st.real().any(|o| o.wid != w.wid && o.layer == 0 && o.pid == w.pid)
        }).cloned().collect();
        for w in low {
            st.fitted.insert(w.wid);
            let up = w.at.y - top.max(sh - w.at.h - 8);
            let Some((x, y)) = title_point(&w, st.real(), st.screen).filter(|_| up > 0) else { continue };
            let (wid, host) = (w.wid, self.host(st, &w));
            st.placed = Some(wid);
            self.background(move |s| { s.drag_from((x, y), (x, y - up)); ms(250); s.settle(wid, host); });
            return;   // one at a time
        }
    }

    /// Keeps the windows on the large desktop off each other, so that each one is whole in macOS's picture. Their Windows windows stay.
    /// A window that finds no room stays where it is, and `capture` shows it as on the usual desktop.
    pub(super) fn separate(&self) {
        let st = &mut *self.state();
        if st.pull.is_some() || st.placed.is_some() || st.place_busy || lock(&self.held).buttons != 0 { return; }
        let quiet = since(self.last_press.load(Relaxed));
        if quiet < 400 || st.real().any(|w| !w.is_app()) { return; }   // a menu would close
        st.parted.retain(|wid, _| st.wins.contains_key(wid));
        // A sheet goes with its window.
        let mut apps: Vec<Win> = st.real().filter(|w| w.is_app() && w.missing == 0 && w.parent.is_none_or(|p| p == 0)).cloned().collect();
        apps.sort_by_key(|w| -w.z);
        let ((sw, sh), top) = (st.screen, st.bar.height());
        for (n, w) in apps.iter().enumerate() {
            let tries = st.parted.get(&w.wid).copied().unwrap_or(0);
            if tries >= 3 || since(w.changed) < 300 { continue; }
            if (w.at.w * 10 > sw * 9 || w.at.h * 10 > sh * 9) && !st.fullscreen.contains_key(&w.wid) {
                // macOS's own zoom fills the desktop: the user means the monitor.
                let k = self.compositor.scale();
                let r = work_area();
                let [x, y, right, bottom] = [r.left, r.top, r.right, r.bottom].map(|v| (v as f32 / k).round() as i32);
                st.parted.insert(w.wid, tries + 1);
                let to = Rect { x: w.at.x.max(0), y: w.at.y.max(top), w: (right - x).min(sw), h: (bottom - y).min(sh - top) };
                let wid = w.wid;
                self.background(move |s| s.place(Place { wid, to, host: Some((x, y)) }));
                return;
            }
            let others: Vec<Rect> = apps.iter().filter(|o| o.wid != w.wid).map(|o| o.at).collect();
            if !others.iter().any(|&o| touch(w.at, o)) { st.parted.remove(&w.wid); continue; }
            // One that isn't in front only moves without coming forward while Command is held: not while the user types.
            if n > 0 && quiet < 1500 { continue; }
            let Some(to) = free_place((w.at.w, w.at.h), &others, st.screen, top) else { continue };
            let Some((x, y)) = title_point(w, st.real(), st.screen) else { continue };
            st.parted.insert(w.wid, tries + 1);
            let (wid, by, host) = (w.wid, (to.0 - w.at.x, to.1 - w.at.y), self.host(st, w));
            st.placed = Some(wid);
            let pressed = self.last_press.load(Relaxed);
            self.background(move |s| {
                let command = |down| { s.command_held.store(down, Relaxed); s.send(&[Event::Key("meta_l", down)]); };
                if n > 0 { command(true); }
                s.drag_from((x, y), (x + by.0, y + by.1));
                if n > 0 { command(false); }
                s.last_press.store(pressed, Relaxed);   // that wasn't the user
                ms(150);
                s.settle(wid, host);
            });
            return;   // one at a time
        }
    }

    /// Takes apps out of macOS's own full screen, a Space without other windows, and into RWSM's.
    pub(super) fn leave_native_fullscreen(&self, st: &mut State) {
        // Per app and not per window: macOS shows a second one on the way, and the shortcut twice would
        // put the app back.
        st.native_fullscreen.retain(|_, t| since(t.0) <= 60_000);
        let fills = |w: &Win, (sw, sh): (i32, i32)| w.at.x == 0 && w.at.y == 0 && w.at.w >= sw && w.at.h >= sh;
        let filling: Vec<(u32, u32)> = st.real().filter(|w| w.layer == 0 && !w.bundle.is_empty() && w.bundle != "com.apple.finder"
            && fills(w, st.screen) && !st.fullscreen.contains_key(&w.wid)).map(|w| (w.wid, w.pid)).collect();
        for (wid, pid) in filling {
            let (last, tries) = st.native_fullscreen.entry(pid).or_default();
            if *tries >= 3 || *tries > 0 && since(*last) < 6000 { continue; }
            (*last, *tries) = (win::ticks(), *tries + 1);
            self.background(move |s| {
                let keys = ["ctrl", "meta_l", "f"];
                s.send(&keys.iter().map(|&k| Event::Key(k, true)).chain(keys.iter().rev().map(|&k| Event::Key(k, false))).collect::<Vec<_>>());
                // It leaves the Space in about a second, and drags don't count until it is still.
                let (mut last, mut still, mut out) = (Rect::default(), 0, false);
                for _ in 0..100 {
                    ms(100);
                    let (at, full) = { let st = s.state(); let Some(w) = st.wins.get(&wid) else { return }; (w.at, fills(w, st.screen)) };
                    still = if at == last { still + 1 } else { 0 };
                    last = at;
                    out |= !full;
                    if out && still >= 9 { s.compositor.set_fullscreen(BASE | wid as u64, true); return; }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::Events;

    #[test]
    fn takes_hold_of_edges() {
        let r = Rect { x: 100, y: 200, w: 400, h: 300 };
        assert_eq!([WMSZ_LEFT, WMSZ_BOTTOM, WMSZ_TOPLEFT, WMSZ_BOTTOMRIGHT, 0].map(|e| grip(e, r)), [Some((100, 350)), Some((300, 499)), Some((107, 207)), Some((492, 492)), None]);
    }

    /// A made-up macOS: the edge under a press follows the pointer, but only when the pointer rested there
    /// before; a press elsewhere brings its window forward. Its list comes late, as over SSH.
    struct Mac { wins: Vec<(u32, u32, Rect)>, at: (i32, i32), since: u64, grab: Option<[bool; 4]>, presses: Vec<(u32, bool)> }

    impl Mac {
        fn take(&mut self, event: Event) {
            match event {
                Event::Move(x, y) => {
                    let to = [(x, 1920), (y, 1080)].map(|(v, size)| ((v as f64 * (size - 1) as f64) / 32767.0).round() as i32);
                    if let (Some([l, t, r, b]), Some((.., w))) = (self.grab, self.wins.last_mut()) {
                        let [x0, y0, x1, y1] = edges(*w);
                        let (x0, x1) = (if l { to[0].min(x1 - 200) } else { x0 }, if r { (to[0] + 1).max(x0 + 200) } else { x1 });
                        let (y0, y1) = (if t { to[1].clamp(30, y1 - 100) } else { y0 }, if b { (to[1] + 1).max(y0 + 100) } else { y1 });
                        *w = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
                    }
                    if (to[0], to[1]) != self.at { (self.at, self.since) = ((to[0], to[1]), win::ticks()); }
                }
                Event::Button(_, true) => {
                    let (x, y) = self.at;
                    let Some(i) = self.wins.iter().rposition(|(.., r)| Win { at: *r, ..Default::default() }.covers(x, y)) else { return };
                    let front = self.wins.remove(i);
                    self.wins.push(front);
                    let [l, t, r, b] = edges(front.2);
                    let near = [x - l, y - t, r - 1 - x, b - 1 - y].map(|d| d <= 1);
                    self.grab = (near.contains(&true) && since(self.since) >= 40).then_some(near);
                    self.presses.push((front.0, self.grab.is_some()));
                }
                Event::Button(_, false) => self.grab = None,
                _ => {}
            }
        }
        fn list(&self) -> String { self.wins.iter().map(|(wid, pid, r)| format!("{wid}|{pid}|0|{}|{}|{}|{}|App|a.b|0", r.x, r.y, r.w, r.h)).collect::<Vec<_>>().join(";") }
    }

    #[test]
    fn mac_windows_follow_a_dragged_edge() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        s.running.store(true, Relaxed);
        let mut mac = Mac { wins: vec![(1, 10, Rect { x: 200, y: 100, w: 600, h: 400 }), (2, 10, Rect { x: 700, y: 60, w: 500, h: 700 })],
            at: (0, 0), since: 0, grab: None, presses: Vec::new() };
        s.apply(Some(&mac.list()));
        // The user has moved them apart on Windows: each keeps its own place.
        s.moved(BASE | 1, 50, 80);
        s.moved(BASE | 2, 900, 90);
        let host = |wid: u32| { let st = &mut *s.state(); let w = st.wins[&wid].clone(); s.host(st, &w) };
        assert_eq!((host(1), host(2)), ((50, 80), (900, 90)));

        // Does this at every step, at least so many, until RWSM is done with the window.
        let mut run = |wid: u32, least: i32, act: &dyn Fn(i32)| {
            mac.presses.clear();
            let mut late = std::collections::VecDeque::from([mac.list(), mac.list(), mac.list()]);
            for step in 0..800 {
                act(step);
                for event in std::mem::take(&mut *lock(&s.queue)) { mac.take(event); }
                late.push_back(mac.list());
                s.apply(late.pop_front().as_deref());
                ms(10);
                let st = s.state();
                if step > least && st.pull.is_none() && !st.place_busy { break; }
            }
            assert!(s.state().pull.is_none() && s.state().placed.is_none());
            assert_eq!(s.state().wins[&wid].at, mac.wins.iter().find(|w| w.0 == wid).unwrap().2);
            (s.state().wins[&wid].at, mac.presses.clone())
        };
        let pull = |wid: u32, edge: u32, by: (i32, i32), steps: i32, step: i32| if step <= steps {
            s.resizing(BASE | wid as u64, edge, (by.0 * step / steps, by.1 * step / steps), step == steps);
        };
        let slow = |wid: u32, edge: u32, by: (i32, i32)| move |step: i32| pull(wid, edge, by, 20, step);
        // Its right edge lies under the other window: that one is never touched.
        let (at, presses) = run(1, 20, &slow(1, WMSZ_RIGHT, (150, 0)));
        assert!((at.w - 750).abs() <= 1 && at.h == 400 && presses.iter().all(|p| p.0 == 1), "{at:?} {presses:?}");
        assert_eq!((host(1), host(2)), ((50, 80), (900, 90)));
        // Smaller than the app allows: it stays at that size, and at its place on Windows' other side.
        let (at, _) = run(1, 20, &slow(1, WMSZ_LEFT, (700, 0)));
        assert_eq!((at.w, at.x + at.w, host(1).0 - at.x), (200, 950, -150));
        // Let go before macOS has the press, and on over the other window: that one gets nothing of it.
        let before = s.state().wins[&1].at;
        let (at, presses) = run(1, 5, &|step| { pull(1, WMSZ_LEFT, (-60, 0), 5, step); if step > 5 { s.mouse_move(BASE | 2, 300 + step, 200); } });
        assert_eq!((at, presses), (Rect { x: before.x - 60, w: before.w + 60, ..before }, vec![(1, true)]));

        // Fullscreen, left again while the window still grows, with the pointer moving: back in its place.
        for toggles in [2, 4] {
            let before = s.state().wins[&1].at;
            let place = host(1);
            let (at, _) = run(1, 40 * toggles, &|step| {
                if step % 40 == 0 && step / 40 < toggles { s.fullscreen(BASE | 1, step / 40 % 2 == 0); }
                s.mouse_move(BASE | 2, 100 + step % 300, 300);
            });
            assert!(same_size(at, before) && (at.x - before.x).abs() <= 2 && (at.y - before.y).abs() <= 2, "{toggles}: {before:?} {at:?}");
            assert_eq!(host(1), place);
        }
        // Beyond macOS's screen, where the Windows desktop goes on: it gets the whole size all the same.
        let (at, _) = run(2, 20, &slow(2, WMSZ_RIGHT, (1000, 0)));
        assert!((at.w - 1500).abs() <= 3 && at.x + at.w <= 1920, "{at:?}");
        assert_eq!(host(2), (900, 90));
        // A click on an edge does nothing in macOS.
        s.resizing(BASE | 1, WMSZ_RIGHT, (1, 0), false);
        s.resizing(BASE | 1, WMSZ_RIGHT, (1, 0), true);
        assert!(s.state().pull.is_none());
    }

    #[test]
    fn finds_room_on_the_large_desktop() {
        let (screen, full) = (crate::runtime::APP_DESKTOP, (1920, 1040));
        let mut wins: Vec<Rect> = Vec::new();
        while let Some((x, y)) = free_place(full, &wins, screen, 24) {
            let r = Rect { x, y, w: full.0, h: full.1 };
            assert!(x + r.w <= screen.0 && y + r.h <= screen.1 && y >= 24 && !wins.iter().any(|&o| touch(r, o)), "{r:?}");
            wins.push(r);
        }
        assert_eq!((wins.len(), wins[0].y), (6, 704));   // maximized ones, and clear of the menus
        assert!(free_place((600, 400), &wins, screen, 24).is_some_and(|(_, y)| y == 24));   // that strip comes last
        assert_eq!(free_place((4097, 100), &[], screen, 24), None);
    }

    #[test]
    fn drags_free_edges() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let st = &mut *s.state();
        let window = |wid, z, x, y, w, h| (wid, Win { wid, z, at: Rect { x, y, w, h }, ..Default::default() });
        st.wins = BTreeMap::from([window(1, 0, 100, 100, 400, 300), window(2, 1, 0, 200, 200, 100)]);
        let w = st.wins[&1].clone();
        assert_eq!(st.free_on_edge(&w, 2), Some((499, 250)));
        let (x, y) = st.free_on_edge(&w, 0).unwrap();   // its middle is under the other window
        assert!(x == 100 && !(200..300).contains(&y));
        st.wins.insert(3, window(3, 2, 0, 0, 1920, 1080).1);
        assert_eq!(st.free_on_edge(&w, 2), None);
    }
}
