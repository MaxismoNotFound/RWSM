//! Gets macOS's screen from the engine and cuts the windows out of it.
use super::pixels::{bar_height, bar_menus, commonest, fill_corners, menu_panel, traffic_lights, WINDOW_RADIUS};
use super::place::MENUS;
use super::watch::trimmed;
use super::*;
use crate::vm::{self, frames::{Frames, Size}};
use crate::win::Handle;
use crate::{qmp, runtime, storage};
use std::time::Instant;
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

/// Part of a picture (left, top, right, bottom; the last ones outside).
type Part = [usize; 4];

fn overlap(a: Part, b: Part) -> bool { a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3] }

/// Copies this part of a picture from another one of the same size, or fills it with a colour.
fn put(to: &mut Frame, [l, t, r, b]: Part, from: Option<&Frame>, color: [u8; 4]) {
    for y in t..b {
        let row = to.row_mut(l, y, r - l);
        match from {
            Some(f) => row.copy_from_slice(f.row(l, y, r - l)),
            None => row.chunks_mut(4).for_each(|p| p.copy_from_slice(&color)),
        }
    }
}

/// Gives the pixels kept of a window the colours it has now: macOS shows a window that isn't in front in
/// others (Safari: a darker page), and the covered part stood out in the old ones. `seen` are points that
/// nothing covers, in both pictures: they tell what became of each colour.
/// False: none changed.
/// shortcut: one new colour for each old one, wherever it is; by area if two parts of a window ever differ.
fn recolor(kept: &mut Frame, now: &Frame, seen: impl Iterator<Item = (usize, usize)>) -> bool {
    let rgb = |[b, g, r, _]: [u8; 4]| [b, g, r, 255];
    let mut became: HashMap<[u8; 4], HashMap<[u8; 4], u32>> = HashMap::new();
    for (x, y) in seen { *became.entry(rgb(kept.at(x, y))).or_default().entry(rgb(now.at(x, y))).or_default() += 1; }
    // Not for a few points, nor for a page that shows something else now.
    let new: HashMap<[u8; 4], [u8; 4]> = became.into_iter().filter_map(|(old, now)| {
        let all: u32 = now.values().sum();
        let (color, n) = now.into_iter().max_by_key(|c| c.1)?;
        (color != old && all >= 8 && n * 2 > all).then_some((old, color))
    }).collect();
    if new.is_empty() { return false; }
    let mut last = ([0; 4], None);   // mostly the same as the pixel before: no need to look it up
    for p in kept.px.chunks_exact_mut(4) {
        let color = rgb([p[0], p[1], p[2], 0]);
        if color != last.0 { last = (color, new.get(&color)); }
        if let Some(c) = last.1 { p.copy_from_slice(c); }
    }
    true
}

/// A menu window's see-through margins in points, from its panel in the picture. macOS 27 has a shadow of
/// about 75 points on all four sides. Without a clear one all around nothing is cut: macOS 26's
/// see-through menus over a dark and a light place would lose a part.
fn margins(raw: Rect, [l, t, r, b]: Part, (pw, ph): (usize, usize), (sx, sy): (f64, f64)) -> [i32; 4] {
    // The picture starts at the screen's edge, the window perhaps outside it.
    let left = (l as f64 / sx) as i32 + (-raw.x).max(0);
    let top = (t as f64 / sy) as i32 + (-raw.y).max(0);
    let (right, bottom) = (((pw - 1 - r) as f64 / sx) as i32, ((ph - 1 - b) as f64 / sy) as i32);
    let trim = [left, top, right, bottom].map(|m| m + 1);
    let inside = trimmed(raw, trim);
    let shadow = trim.iter().all(|&m| m > 11) && (left - right).abs() <= 25 && (top - bottom).abs() <= 35;
    if shadow && inside.w >= 60 && inside.h >= 24 { trim } else { [0; 4] }
}

/// What `capture` remembers of a window.
#[derive(Default)]
struct Seen {
    /// Its place on the screen, and what is shown.
    place: Option<Part>,
    shown: Option<Arc<Mutex<Frame>>>,
    /// Pixels known to be its own, for the parts other windows cover. Taken only when a window list read
    /// after them still had the same stack: macOS switches windows on the screen before the list says
    /// so, and a copy of the window now in front stayed in the one behind.
    clean: Option<Frame>,
    /// Such pixels waiting for that: with how many lists had been read, and when, and the parts that
    /// were covered then.
    waiting: Option<(Frame, u64, u64, Vec<Part>)>,
    /// Shown since then with other pixels: they wait next.
    behind: bool,
    /// Shown while the stack was changing: again once it has settled.
    redo: bool,
    /// Shown with nothing in front of it.
    alone: bool,
    /// When `waiting` was last taken of a window that nothing covers.
    kept: u64,
    /// When a menu opened from RWSM's bar was last there.
    menu: u64,
}

/// `at`: the window's place in macOS that it shows.
/// `new`: its pixels, or the part of `Seen::shown` that is new already.
struct Picture { wid: u32, at: Rect, new: New, radius: f64 }
enum New { Frame(Frame), Part(Part) }

/// Copies what changed of a window at this place on the screen. `rows`: see Screen. Gives the part in the window.
fn copy_changed(to: &mut Frame, f: &Frame, rows: &[u64], [l, t, r, b]: Part) -> Option<Part> {
    let unit = f.w.div_ceil(64);
    let mut part: Option<Part> = None;
    for y in t..b {
        let mut bits = rows[y] & u64::MAX << (l / unit) & u64::MAX >> (63 - (r - 1) / unit);
        while bits != 0 {
            let first = bits.trailing_zeros() as usize;
            let n = (bits >> first).trailing_ones() as usize;
            bits &= u64::MAX.checked_shl((first + n) as u32).unwrap_or(0);
            let (x, end) = ((first * unit).max(l), ((first + n) * unit).min(r));
            let row = to.row_mut(x - l, y - t, end - x);
            row.copy_from_slice(f.row(x, y, end - x));
            row.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            let p = part.get_or_insert([x - l, y - t, 0, 0]);
            *p = [p[0].min(x - l), p[1], p[2].max(end - l), y - t + 1];
        }
    }
    part
}

impl Streamer {
    pub(super) fn screen_loop(&self) {
        while self.running() {
            if self.watching() {
                let pid = vm::launch::pid(&self.root, runtime::VM);
                if let Some(frames) = (pid != 0).then(|| Frames::open(pid)).flatten() {
                    self.share_screen(&frames, pid);
                    self.live.store(false, Relaxed);
                }
            }
            for _ in 0..10 { if self.running() { ms(100); } }
        }
    }

    /// Keeps `screen` as the memory has it that the engine shares. Until the engine ends.
    fn share_screen(&self, frames: &Frames, pid: u32) {
        let Some(engine) = Handle::new(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) }) else { return };
        let mut last = Size::default();
        while self.running() && self.watching() && unsafe { WaitForSingleObject(engine.0, 0) } == WAIT_TIMEOUT {
            let size = frames.size();
            if size.bytes().is_some() {
                let s = &mut *lock(&self.screen);
                if size != last || (s.frame.w, s.frame.h) != (size.w, size.h) { s.frame = Frame::new(size.w, size.h); s.renew(); }
                last = size;
                let (rows, unit) = (&mut s.rows, size.w.div_ceil(64));
                let changed = frames.copy_each(size, &mut s.frame.px, |y, from, to| rows[y] |= u64::MAX << (from / unit) & u64::MAX >> (63 - (to - 1) / unit));
                if let Some(part) = changed { s.changed(part); }
                if changed.is_some() { self.wake_capture(); }
                self.live.store(true, Relaxed);
            }
            frames.ask();
            frames.wait(Duration::from_millis(500));
        }
    }

    /// Without it the screen comes from screendumps: as fast as they come after input, else about
    /// 6 a second.
    pub(super) fn dump_loop(&self) {
        let vm = self.root.join("runtime\\reims-ctl\\vms\\rwsm-default");
        let qmp = qmp::Session::new(vm.join("rwsm-cap.sock"), qmp::Client::new(vm.join("qmp.sock")));
        let picture = storage::temp_folder().join("rwsm_stream_frame.ppm");
        while self.running() {
            if !self.watching() || self.live.load(Relaxed) || self.state().wins.is_empty() { ms(100); continue; }
            let start = Instant::now();
            if qmp.screendump(&picture).is_err() { ms(300); continue; }
            self.dump_ms.store(start.elapsed().as_millis() as u64, Relaxed);
            let file = std::fs::read(&picture).unwrap_or_default();
            let Some((w, h, rgb)) = qmp::read_ppm(&file) else { ms(50); continue };
            let px = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
            if !self.live.load(Relaxed) { let s = &mut *lock(&self.screen); s.frame = Frame { w, h, px }; s.renew(); }
            self.wake_capture();
            let busy = since(self.last_input.load(Relaxed)) < 900 || since(self.stack_changed.load(Relaxed)) < 900;
            if !busy { sleep(Duration::from_millis(160).saturating_sub(start.elapsed())); }
        }
    }

    pub(super) fn capture_loop(&self) {
        let mut seen: HashMap<u32, Seen> = HashMap::new();
        let (mut stack_seen, mut last_full) = (0, 0);
        while self.running() {
            // Woken by new pixels and window lists.
            std::thread::park_timeout(Duration::from_millis(100));
            let (wins, pull, placed, fullscreen): (Vec<Win>, _, _, HashSet<u32>) = {
                let st = self.state();
                (st.wins.values().cloned().collect(), st.pull.as_ref().map(|p| (p.wid, p.wanted())), st.placed, st.fullscreen.keys().copied().collect())
            };
            let open = |wid: &u32| wins.iter().any(|w| w.wid == *wid);
            seen.retain(|wid, _| open(wid));
            lock(&self.frames).retain(|wid, _| open(wid));
            if wins.is_empty() { continue; }
            let stack_changed = self.stack_changed.load(Relaxed);
            // The stack changed: every window again once it settles, with the parts now covered.
            if std::mem::replace(&mut stack_seen, stack_changed) != stack_changed { seen.values_mut().for_each(|s| s.redo |= !s.alone); }
            let mut pictures = Vec::new();
            {
                let screen = &mut *lock(&self.screen);
                let rows = std::mem::replace(&mut screen.rows, vec![0; screen.frame.h]);
                let f = &screen.frame;
                if f.w == 0 || f.h == 0 { continue; }
                let mut dirty = screen.dirty.take().unwrap_or_default();
                if since(last_full) > 2000 { dirty = [0, 0, f.w, f.h]; last_full = win::ticks(); }
                let points = self.state().screen;
                let scale = (f.w as f64 / points.0 as f64, f.h as f64 / points.1 as f64);
                // macOS's screen has just changed its size, and the reporter hasn't said so yet.
                if (scale.0 - scale.1).abs() > 0.02 { screen.renew(); continue; }
                self.compositor.set_density(scale.0 as f32);
                if dirty[2] > 0 && (dirty[1] as f64) < 48.0 * scale.1 && f.w > 200 && f.h > 100 { self.find_menus(f, scale); }
                let parents: HashMap<u32, u32> = wins.iter().filter_map(|w| Some((w.wid, w.parent?))).collect();
                for w in &wins {
                    let pulled = pull.filter(|p| p.0 == w.wid).map(|p| p.1);
                    let square = fullscreen.contains(&w.wid) || w.wid == DESKTOP;
                    let s = seen.entry(w.wid).or_default();
                    if placed == Some(w.wid) && s.shown.is_some() { s.redo = true; continue; }
                    if let Some(mut picture) = self.cut(f, scale, (dirty, &rows), w, &wins, &parents, pulled, s) {
                        if square { picture.radius = 0.0; }
                        pictures.push(picture);
                    }
                }
            }
            for picture in pictures { self.present(picture, &mut seen); }
        }
    }

    /// Finds where the front app's menus are in macOS's menu bar.
    fn find_menus(&self, f: &Frame, (sx, sy): (f64, f64)) {
        let exact = self.state().bar.exact_h;
        let h = exact.map_or_else(|| bar_height(f, (32.0 * sy) as usize), |h| ((h as f64 * sy).round() as usize).min(f.h));
        if (h as f64) < (18.0 * sy).floor() { return; }
        let Some((x0, x1)) = bar_menus(f, h, sx) else { return };
        let bar = &mut self.state().bar;
        (bar.x0, bar.x1) = ((x0 as f64 / sx) as i32, (x1 as f64 / sx) as i32);
        bar.h = exact.unwrap_or((h as f64 / sy) as i32);
    }

    /// A window's picture out of the screen, when it has to be shown anew.
    #[allow(clippy::too_many_arguments)]
    fn cut(&self, f: &Frame, (sx, sy): (f64, f64), (dirty, rows): (Part, &[u64]), w: &Win, wins: &[Win], parents: &HashMap<u32, u32>, pulled: Option<Rect>, seen: &mut Seen) -> Option<Picture> {
        let is_bar = w.wid == BAR;
        let px = |r: Rect| [(r.x as f64 * sx) as i32, (r.y as f64 * sy) as i32, (r.w as f64 * sx) as i32, (r.h as f64 * sy) as i32];
        let mut at = w.at;
        if let Some(to) = pulled {
            // The pixels are ahead of the window list: a window getting smaller would show a strip of what is
            // behind it. Not once a side has stopped: the app may not go that far.
            let inside = |from: i32, size: i32, to: i32, to_size: i32| { let start = from.max(to); (start, (from + size).min(to + to_size) - start) };
            let ((l, width), (t, height)) = (inside(at.x, at.w, to.x, to.w), inside(at.y, at.h, to.y, to.h));
            if since(w.sized[0]) < 200 && width >= 40 { (at.x, at.w) = (l, width); }
            if since(w.sized[1]) < 200 && height >= 40 { (at.y, at.h) = (t, height); }
        }
        let [x, y, pw, ph] = px(at);
        // The bar is drawn as wide as its app's window, whatever the screen's width.
        let (right, bottom) = if is_bar { (x + pw, y + ph) } else { ((x + pw).min(f.w as i32), (y + ph).min(f.h as i32)) };
        let (x, y) = (x.max(0), y.max(0));
        if right <= x || bottom <= y || is_bar && (x as usize >= f.w || y as usize >= f.h) { return None; }
        let place = [x, y, right, bottom].map(|v| v as usize);
        let (x, y, pw, ph) = (place[0], place[1], place[2] - place[0], place[3] - place[1]);
        let scale = sx.min(sy);
        // macOS moves the pixels before it says so: a window that moves or changes its size would show the
        // wrong place, with a strip of the desktop at one edge. The last whole picture stays until it is
        // still, except while the user drags the edge.
        let still = since(w.changed);
        if pulled.is_none() && (still < 60 || w.is_app() && seen.shown.is_some() && still < 250) { seen.redo = true; return None; }
        let stack_changed = self.stack_changed.load(Relaxed);
        let settled = since(stack_changed) > 250;
        // A menu from RWSM's bar is elsewhere on Windows, but on macOS's screen it lies over windows, and is
        // there before the list says so and still fading after. Until it is gone, app windows show only
        // pixels known to be their own.
        if wins.iter().any(|o| o.from_bar) { seen.menu = win::ticks(); }
        let menus = since(seen.menu) < 100 || since(self.bar_clicked.load(Relaxed)) < 400 || !settled && since(seen.menu) < 1000;
        let hold = menus && w.is_app() && pulled.is_none() && seen.shown.is_some() && !(self.state().large && w.at.y > MENUS);
        // Two lists on: the one being read when the pixels were taken may have begun before them. Also when
        // nothing changes on the screen, or a window soon covered would have none of its own.
        let (lists, now) = (self.lists.load(Relaxed), win::ticks());
        if settled && seen.waiting.as_ref().is_some_and(|w| lists >= w.1 + 2 && stack_changed < w.2) {
            let (mut frame, .., parts) = seen.waiting.take()?;
            // Not earlier: a window that grows is on the screen before the list says so, and its colours
            // became this one's for good.
            if let Some(clean) = seen.clean.as_mut().filter(|c| !parts.is_empty() && (c.w, c.h) == (frame.w, frame.h)) {
                let free = |&(x, y): &(usize, usize)| !parts.iter().any(|&[l, t, r, b]| (l..r).contains(&x) && (t..b).contains(&y));
                // Slanted, so that every row and column is seen: soft shadows have one-pixel lines.
                if recolor(clean, &frame, (0..frame.h).flat_map(|y| (y * 3 % 8..frame.w).step_by(8).map(move |x| (x, y))).filter(free)) {
                    for &part in &parts { put(&mut frame, part, Some(clean), [0; 4]); }
                    seen.redo = true;
                }
            }
            seen.clean = Some(frame);
            seen.redo |= std::mem::take(&mut seen.behind);
        }
        if !(settled && seen.redo) && seen.place == Some(place) && seen.shown.is_some() && !overlap(dirty, place) { return None; }
        // Other windows in front of it, with their shadows: those pixels aren't its own. Its app's lists,
        // sheets and menus are left, their windows cover that place on Windows too. Not a menu opened from
        // RWSM's bar, which is elsewhere on Windows, nor the app's other windows, which can be.
        let inside = |[l, t, r, b]: [f64; 4]| -> Option<Part> {
            let part = [(l * sx) as i32 - x as i32, (t * sy) as i32 - y as i32, (r * sx) as i32 - x as i32, (b * sy) as i32 - y as i32];
            let part = [part[0].max(0), part[1].max(0), part[2].min(pw as i32), part[3].min(ph as i32)];
            (part[0] < part[2] && part[1] < part[3]).then(|| part.map(|v| v as usize))
        };
        let (mut covers, mut attached): (Vec<Part>, Vec<Part>) = Default::default();
        for o in wins.iter().filter(|o| !is_bar && o.wid != w.wid && o.wid != BAR && o.z > w.z) {
            let edges = |r: Rect| [r.x, r.y, r.x + r.w, r.y + r.h].map(f64::from);
            if o.pid == w.pid && !o.from_bar && (!o.is_app() || attached_to(o.wid, w.wid, parents)) {
                attached.extend(inside(edges(o.at)));
            } else {
                // A front window's shadow, the largest one macOS draws.
                let [l, t, r, b] = edges(o.raw);
                covers.extend(inside([l - 56.0, t - 40.0, r + 56.0, b + 76.0]));
            }
        }
        // Nothing covers it and it is where it was: only what changed is copied, once. That is every window on the large desktop.
        if let Some(shown) = seen.shown.clone().filter(|_| !is_bar && !hold && !seen.redo && seen.place == Some(place) && covers.is_empty() && attached.is_empty()) {
            let shown = &mut *lock(&shown);
            if (shown.w, shown.h) == (pw, ph) {
                let part = copy_changed(shown, f, rows, place);
                if settled && part.is_some() && since(seen.kept) > 500 { (seen.kept, seen.waiting) = (now, Some((shown.clone(), lists, now, Vec::new()))); }
                return part.map(|part| Picture { wid: w.wid, at, new: New::Part(part), radius: scale * self.radius(w) });
            }
        }
        seen.redo = !settled || hold;
        seen.alone = covers.is_empty() && attached.is_empty();
        let mut frame = Frame::new(pw, ph);
        let own = &mut frame;
        if is_bar {
            let (x0, x1, h) = { let bar = &self.state().bar; (bar.x0, bar.x1, bar.h) };
            let rows = ((h as f64 * sy).round() as usize).clamp(1, ph.min(f.h - y));
            let margin = ((BAR_MARGIN as f64 * sx).round() as usize).min(pw);
            let menus = (((x1 - x0).max(0) as f64 * sx) as usize).min(pw - margin).min(f.w - x);
            for row in 0..rows {
                // An empty part's colour from the middle, away from a menu the pointer lights up.
                put(own, [0, row, pw, row + 1], None, f.at(f.w / 2, y + row));
                own.row_mut(margin, row, menus).copy_from_slice(f.row(x, y + row, menus));
            }
        } else {
            for row in 0..ph { own.row_mut(0, row, pw).copy_from_slice(f.row(x, y + row, pw)); }
        }
        own.px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        seen.place = Some(place);
        let picture = |frame, radius| Some(Picture { wid: w.wid, at, new: New::Frame(frame), radius });
        if is_bar { return picture(frame, 0.0); }
        let radius = scale * self.radius(w);

        if (w.from_bar || w.layer == POPUP) && w.trim.is_none() && pw > 40 && ph > 40 {
            let (color, panel) = menu_panel(own);
            seen.place = None;
            // Not painted yet: only the dark desktop is there.
            if color[..3].iter().all(|&c| c < 28) && still < 200 { return None; }
            let panel = {
                let st = &mut *self.state();
                let m = st.wins.get_mut(&w.wid).filter(|m| (m.raw.w, m.raw.h) == (w.raw.w, w.raw.h))?;
                let trim = margins(m.raw, panel, (pw, ph), (sx, sy));
                (m.trim, m.at, m.changed) = (Some(trim), trimmed(m.raw, trim), 0);
                let panel = m.clone();
                self.sync(st, w.wid);
                panel
            };
            return self.cut(f, (sx, sy), (dirty, rows), &panel, wins, parents, pulled, seen);   // the panel alone
        }

        let same_size = |f: &Frame| (f.w, f.h) == (pw, ph);
        if !seen.clean.as_ref().is_some_and(same_size) { seen.clean = None; }
        if hold && seen.clean.is_none() { return None; }
        // Never seen: its own background, the commonest colour in what is free of it.
        let color = if seen.clean.is_some() || covers.is_empty() && attached.is_empty() { [0; 4] } else {
            let free = |x: usize, y: usize| !covers.iter().any(|&[l, t, r, b]| (l..r).contains(&x) && (t..b).contains(&y));
            let rows = (60.min(ph - 1)..ph).step_by((ph / 16).max(1));
            commonest(rows.flat_map(|y| (0..pw).step_by(3).map(move |x| (x, y))).filter(|&(x, y)| free(x, y)).map(|(x, y)| own.at(x, y))).unwrap_or([236, 236, 236, 255])
        };
        for &part in &covers { put(own, part, seen.clean.as_ref(), color); }
        if !settled { seen.waiting = None; return if hold { None } else { picture(frame, radius) }; }
        seen.behind = seen.waiting.as_ref().is_some_and(|(f, _, taken, _)| same_size(f) && stack_changed < *taken);
        if !seen.behind {
            // Under its app's lists and sheets as before, so that one doesn't stay there after it closed.
            let mut keep = own.clone();
            for &part in &attached { put(&mut keep, part, seen.clean.as_ref(), color); }
            covers.extend(attached);
            seen.waiting = Some((keep, lists, now, covers));
        }
        if hold { frame.clone_from(seen.clean.as_ref()?); }
        picture(frame, radius)
    }

    fn radius(&self, w: &Win) -> f64 { if w.is_app() { WINDOW_RADIUS } else if w.from_bar || w.layer == POPUP { 16.0 } else { 10.0 } }

    /// Shapes a picture and shows the part that changed.
    fn present(&self, picture: Picture, seen: &mut HashMap<u32, Seen>) {
        let Picture { wid, at, new, radius } = picture;
        let Some(seen) = seen.get_mut(&wid) else { return };
        let new_part = match new { New::Part(part) => Some(part), _ => None };
        let (shown, dirty) = match new {
            New::Part(part) => (seen.shown.clone().expect("a part is one of it"), Some(part)),
            New::Frame(mut frame) => {
                fill_corners(&mut frame, radius);
                let dirty = seen.shown.as_ref().map(|s| lock(s)).filter(|s| (s.w, s.h) == (frame.w, frame.h)).map(|shown| {
                    let same = |y: &usize| shown.row(0, *y, frame.w) == frame.row(0, *y, frame.w);
                    let top = (0..frame.h).take_while(same).count();
                    [0, top, frame.w, frame.h - (top..frame.h).rev().take_while(same).count()]
                });
                if dirty.is_some_and(|[_, top, _, bottom]| top == bottom) { return; }
                (Arc::new(Mutex::new(frame)), dirty)
            }
        };
        {
            let frame = &mut *lock(&shown);
            if matches!(new_part, Some([_, t, _, b]) if (t as f64) < radius || b as f64 > frame.h as f64 - radius) { fill_corners(frame, radius); }
            let rect = dirty.map(|[l, t, r, b]| Rect { x: l as i32, y: t as i32, w: (r - l) as i32, h: (b - t) as i32 });
            if !self.compositor.present(BASE | wid as u64, frame.w as u32, frame.h as u32, &frame.px, rect) {
                // `shown` has pixels now that nobody saw: all of it next time.
                if new_part.is_some() { seen.shown = None; }
                seen.redo = true;
                return;
            }
            self.frames_shown.fetch_add(1, Relaxed);
            if self.latency_wanted.swap(false, Relaxed) { self.latency_ms.store(since(self.last_input.load(Relaxed)), Relaxed); }
            if dirty.is_none_or(|d| d[1] < 56) {
                let [yellow, green] = traffic_lights(frame);
                if let Some(w) = self.state().wins.get_mut(&wid) { (w.yellow, w.green) = (yellow.unwrap_or(w.yellow), green.unwrap_or(w.green)); }
            }
        }
        // Another size than before: its window takes it now, not when the list said so.
        if dirty.is_none() && wid != DESKTOP { self.sync_at(&mut self.state(), wid, at); }
        lock(&self.frames).insert(wid, shown.clone());
        seen.shown = Some(shown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Picture { fn frame(self) -> Frame { let New::Frame(f) = self.new else { panic!("only a part") }; f } }

    #[test]
    fn copies_only_the_pieces_that_changed() {
        let mut screen = Frame::new(4096, 8);
        for (i, p) in screen.px.chunks_mut(4).enumerate() { p.copy_from_slice(&[i as u8, (i >> 8) as u8, 3, 0]); }
        let mut rows = vec![0; 8];
        let window = [100, 2, 4096, 7];
        let mut shown = Frame::new(3996, 5);
        assert_eq!(copy_changed(&mut shown, &screen, &rows, window), None);
        // Beside the window, above it, and two pieces in it: one over its left edge, one at the screen's.
        (rows[3], rows[1], rows[4]) = (1, 2, 2 | 1 << 63);
        assert_eq!(copy_changed(&mut shown, &screen, &rows, window), Some([0, 2, 3996, 3]));
        let at = |x: usize| { let [b, g, ..] = screen.at(100 + x, 4); [b, g, 3, 255] };
        assert_eq!([0, 27, 28, 3931, 3932, 3995].map(|x| shown.at(x, 2)), [at(0), at(27), [0; 4], [0; 4], at(3932), at(3995)]);
        copy_changed(&mut shown, &screen, &[u64::MAX; 8], window);
        assert!((0..5).all(|y| (0..3996).all(|x| shown.at(x, y)[..3] == screen.at(x + 100, y + 2)[..3])));
    }

    #[test]
    fn cuts_menu_shadows() {
        let raw = Rect { x: 100, y: 30, w: 400, h: 300 };
        // macOS 27: a shadow all around, at two pixels per point.
        assert_eq!(margins(raw, [150, 140, 649, 449], (800, 600), (2.0, 2.0)), [76, 71, 76, 76]);
        // macOS 26: the window is the menu, and one side alone is no shadow.
        assert_eq!(margins(raw, [0, 0, 399, 299], (400, 300), (1.0, 1.0)), [0; 4]);
        assert_eq!(margins(raw, [90, 0, 399, 299], (400, 300), (1.0, 1.0)), [0; 4]);
        // Partly left of the screen: the margin counts from the window's edge.
        assert_eq!(margins(Rect { x: -40, ..raw }, [35, 75, 283, 224], (360, 300), (1.0, 1.0)), [76, 76, 77, 76]);
        // Too little left to be a menu.
        assert_eq!(margins(raw, [180, 130, 219, 169], (400, 300), (1.0, 1.0)), [0; 4]);
    }

    /// A menu from RWSM's bar never shows in the window below it, neither before the list has it nor while it
    /// fades after.
    #[test]
    fn hides_bar_menus() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let screen = |menu: u8| {
            let mut screen = Frame { w: 400, h: 300, px: [200, 200, 200, 0].repeat(400 * 300) };
            if menu > 0 { put(&mut screen, [60, 50, 160, 200], None, [menu; 4]); }
            screen
        };
        let at = Rect { x: 50, y: 50, w: 300, h: 200 };
        let app = Win { wid: 1, pid: 10, at, raw: at, ..Default::default() };
        let below = Rect { x: 60, y: 30, w: 100, h: 170 };
        let menu = Win { wid: 2, pid: 10, layer: POPUP, z: 1, at: below, raw: below, from_bar: true, ..Default::default() };
        let mut seen = Seen::default();
        // Shows what `cut` gives, as capture_loop does, and says whether all of it is the window's own.
        let mut look = |screen: Frame, wins: &[Win]| {
            s.lists.fetch_add(2, Relaxed);
            let Some(p) = s.cut(&screen, (1.0, 1.0), ([0, 0, 400, 300], &[u64::MAX; 300]), &wins[0], wins, &HashMap::new(), None, &mut seen) else { return true };
            if let New::Frame(f) = p.new { seen.shown = Some(Arc::new(Mutex::new(f))); }
            lock(seen.shown.as_ref().unwrap()).px.chunks(4).all(|p| p[..3] == [200; 3])
        };
        for _ in 0..3 { assert!(look(screen(0), &[app.clone()])); }
        s.bar_clicked.store(win::ticks(), Relaxed);
        assert!(look(screen(9), &[app.clone()]));
        let both = [app.clone(), menu];
        s.stack_changed.store(win::ticks(), Relaxed);
        assert!(look(screen(9), &both));
        ms(260);
        for _ in 0..3 { assert!(look(screen(9), &both)); }
        s.stack_changed.store(win::ticks(), Relaxed);
        assert!(look(screen(120), &[app.clone()]));
        ms(410);
        // All is live again.
        assert!(look(screen(0), &[app.clone()]) && !look(screen(9), &[app]));
    }

    /// A window that isn't in front any more has other colours (Safari: a darker page). What another one
    /// covers takes them too, or it stood out as a pale rectangle.
    #[test]
    fn covered_parts_take_the_new_colours() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let looks = |page: u8, side: u8| {
            let mut f = Frame { w: 400, h: 300, px: [page, page, page, 0].repeat(400 * 300) };
            put(&mut f, [0, 0, 90, 300], None, [side, side, side, 0]);
            put(&mut f, [200, 0, 210, 300], None, [9, 9, 200, 0]);   // the same in both
            for x in 90..99 { put(&mut f, [x, 0, x + 1, 300], None, [if page == 246 { 150 + x as u8 } else { page }, page, page, 0]); }   // a shadow
            f
        };
        let window = |wid, pid, z, at: Rect| Win { wid, pid, z, at, raw: at, ..Default::default() };
        let back = window(1, 10, 0, Rect { x: 0, y: 0, w: 400, h: 300 });
        let front = window(2, 20, 1, Rect { x: 60, y: 100, w: 240, h: 60 });
        let mut seen = Seen::default();
        let mut cut = |screen: &Frame, dirty: Part, wins: &[Win]| s.cut(screen, (1.0, 1.0), (dirty, &[u64::MAX; 300]), &wins[0], wins, &HashMap::new(), None, &mut seen);
        let (active, none) = (looks(246, 242), [0; 4]);
        cut(&active, [0, 0, 400, 300], &[back.clone()]).unwrap();
        // Its pixels are its own two lists later, though nothing on the screen has changed since.
        s.lists.store(2, Relaxed);
        cut(&active, none, &[back.clone()]);
        let (mut screen, wanted) = (looks(236, 250), looks(236, 250));
        put(&mut screen, [60, 100, 300, 160], None, [77, 7, 7, 0]);
        let all = [0, 0, 400, 300];
        let wins = [back, front];
        let same = |a: &Frame| a.px.chunks(4).zip(wanted.px.chunks(4)).all(|(a, b)| a[..3] == b[..3]);
        // The list tells of the front window, and 250 ms later the stack counts as settled.
        let stacked = || { s.stack_changed.store(win::ticks(), Relaxed); ms(260); };
        stacked();
        cut(&screen, all, &wins).unwrap();
        s.lists.store(4, Relaxed);
        assert!(same(&cut(&screen, none, &wins).unwrap().frame()));
        // The front window grows on the screen before the list says so, in the colour of the side: the
        // page doesn't take that one, or both would be one colour from then on.
        let mut ahead = screen.clone();
        put(&mut ahead, [90, 0, 400, 300], None, [250, 250, 250, 0]);
        cut(&ahead, all, &wins);
        s.lists.store(6, Relaxed);
        stacked();
        cut(&screen, all, &wins).unwrap();
        s.lists.store(8, Relaxed);
        cut(&screen, none, &wins);
        assert!(same(&cut(&screen, all, &wins).unwrap().frame()));
    }

    /// Two apps' windows on a made-up screen; the compositor isn't started, so nothing is shown.
    #[test]
    fn hides_other_windows_pixels() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let mut screen = Frame { w: 400, h: 300, px: [1, 1, 1, 0].repeat(400 * 300) };
        put(&mut screen, [50, 50, 350, 250], None, [200, 200, 200, 0]);
        let window = |wid, pid, z, at: Rect| Win { wid, pid, z, at, raw: at, ..Default::default() };
        let back = window(1, 10, 0, Rect { x: 50, y: 50, w: 300, h: 200 });
        let front = window(2, 20, 1, Rect { x: 180, y: 120, w: 80, h: 40 });
        let all = [0, 0, 400, 300];
        let mut seen = Seen::default();
        let cut = |screen: &Frame, wins: &[Win], seen: &mut Seen| s.cut(screen, (1.0, 1.0), (all, &[u64::MAX; 300]), &wins[0], wins, &HashMap::new(), None, seen);
        // Alone, for two rounds of lists: its pixels become its own.
        for lists in [0, 2] {
            s.lists.store(lists, Relaxed);
            assert_eq!(cut(&screen, &[back.clone()], &mut seen).unwrap().frame().at(10, 10), [200, 200, 200, 255]);
        }
        assert!(seen.clean.is_some());
        put(&mut screen, [180, 120, 260, 160], None, [9, 9, 9, 0]);
        let covered = cut(&screen, &[back.clone(), front.clone()], &mut seen).unwrap();
        assert!(covered.frame().px.chunks(4).all(|p| p == [200, 200, 200, 255]));
        // Never seen alone: the background's colour. The app's own sheet stays.
        assert_eq!(cut(&screen, &[back.clone(), front.clone()], &mut Seen::default()).unwrap().frame().at(150, 90), [200, 200, 200, 255]);
        let sheet = Win { pid: 10, ..front };
        assert_eq!(cut(&screen, &[back, sheet], &mut Seen::default()).unwrap().frame().at(150, 90), [9, 9, 9, 255]);
    }
}
