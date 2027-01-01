//! What the user does to the windows, sent on to macOS, and the menu bar strip above them.
use super::input::{batches, qcode, Button, Cadence};
use super::pixels::draggable;
use super::*;
use crate::compositor::Events;
use crate::log::{self, Level};
use crate::{qmp, ssh};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, HTCAPTION, HTCLIENT, HTMAXBUTTON, HTMINBUTTON, SM_SWAPBUTTON};

pub(super) const CLICK_DOWN: Event = Event::Button(Button::Left, true);
pub(super) const CLICK_UP: Event = Event::Button(Button::Left, false);

/// The pointer at this point of macOS's screen.
pub(super) fn absolute((w, h): (i32, i32), (x, y): (i32, i32)) -> Event {
    // Rounded up: macOS makes w / 32768 points of each step, and a hair less was the point before.
    let to = |at: i32, size: i32| (at.clamp(0, size - 1) as u64 * 32767).div_ceil((size as u64 - 1).max(1)) as i32;
    Event::Move(to(x, w), to(y, h))
}

/// Whether Windows says this key or button is down.
fn down(vk: u16) -> bool { unsafe { GetAsyncKeyState(vk as i32) < 0 } }

impl Streamer {
    fn queue(&self, events: &[Event]) {
        ssh::touch();
        lock(&self.queue).extend_from_slice(events);
        if let Some(t) = self.input_thread.get() { t.unpark(); }
    }

    /// Sends the user's input to macOS.
    pub(super) fn send(&self, events: &[Event]) {
        let now = win::ticks();
        self.last_input.store(now, Relaxed);
        if events.iter().any(|e| matches!(e, Event::Button(_, true) | Event::Key(_, true) | Event::Notch(_))) { self.last_press.store(now, Relaxed); }
        self.queue(events);
    }

    pub(super) fn input_loop(&self) {
        // Its own connection, kept open: a new one for each key cost a handshake.
        let vm = self.root.join("runtime\\reims-ctl\\vms\\rwsm-default");
        let qmp = qmp::Session::new(vm.join("rwsm-in.sock"), qmp::Client::new(vm.join("qmp.sock")));
        let mut cadence = Cadence::default();
        while self.running() {
            let events = std::mem::take(&mut *lock(&self.queue));
            if events.is_empty() { std::thread::park_timeout(Duration::from_millis(200)); continue; }
            for batch in batches(&events) {
                let wait = cadence.wait(&batch, win::ticks());
                if wait > 0 { ms(wait); }
                // The engine can stand still for a moment (a slow drive, a busy macOS). The rest is never dropped:
                // a lost release left a key held down in macOS.
                let command = batch.command();
                let mut result = Ok(String::new());
                for attempt in 0..3 {
                    if attempt > 0 { ms(50); }
                    result = qmp.execute(&command, Duration::from_secs(3));
                    if result.is_ok() || !self.running() { break; }
                }
                if let Err(e) = result {
                    log::event(&self.root, Level::Warn, "input", &format!("The engine didn't take an input event: {}", e.chars().take(200).collect::<String>()));
                    continue;
                }
                cadence.sent(&batch, win::ticks());
                if matches!(batch.event, Some(Event::Button(..) | Event::Key(..))) { self.latency_wanted.store(true, Relaxed); self.wake_capture(); }
            }
        }
    }

    /// The window and the point in macOS under this point of a Windows window. None where there is nothing
    /// of macOS: beside the menus in RWSM's bar.
    fn locate(&self, id: u64, x: i32, y: i32) -> Option<(Win, (i32, i32))> {
        let st = self.state();
        let w = st.wins.get(&wid(id)?)?.clone();
        let mut at = (w.at.x + x, w.at.y + y);
        if w.wid == BAR {
            if y >= st.bar.h || x < BAR_MARGIN { return None; }
            at.0 = (at.0 - BAR_MARGIN).min(st.bar.x1);
        }
        Some((w, at))
    }

    /// RWSM has macOS's pointer now: does this, which clicks there, when it is free again. False: it is free.
    fn later(&self, f: impl FnOnce(&Streamer) + Send + 'static) -> bool {
        let steering = self.state().steering();
        if steering { self.background(move |s| { while s.running() && s.state().steering() { ms(20); } f(s); }); }
        steering
    }

    /// Brings a window to the front in macOS, before a click at this point or without one. False: it is
    /// covered, and the click must not go on, or it would hit the window in front.
    pub(super) fn bring_forward(&self, w: &Win, click: Option<(i32, i32)>) -> bool {
        if !w.is_app() || w.wid == DESKTOP { return true; }
        let (free, screen) = {
            let st = self.state();
            let in_front = match click { Some((x, y)) => !covered(st.real(), w.z, x, y), None => !st.real().any(|o| o.z > w.z) };
            if in_front { return true; }
            (title_point(w, st.real(), st.screen), st.screen)
        };
        let recently = since(self.raised_at.load(Relaxed)) < 300;
        if recently && self.raised_pid.load(Relaxed) == w.pid { return true; }
        if let Some(point) = free {
            // A click on its title bar comes in order before the user's own; `open` over SSH may be late.
            self.raised_pid.store(w.pid, Relaxed);
            self.raised_at.store(win::ticks(), Relaxed);
            self.send(&[absolute(screen, point), CLICK_DOWN, CLICK_UP]);
            return true;
        }
        if !w.bundle.is_empty() && !recently {
            self.raised_pid.store(0, Relaxed);
            self.raised_at.store(win::ticks(), Relaxed);
            self.raise(w.bundle.clone());
        }
        false
    }

    /// Lets go in macOS of what Windows no longer holds down (`all`: of everything), except this key or
    /// button, whose own event is on its way.
    fn release(&self, all: bool, key: Option<&str>, button: Option<Button>) {
        let mut events = Vec::new();
        let held = &mut *lock(&self.held);
        held.keys.retain(|&name, &mut vk| {
            let keep = Some(name) == key || !all && down(vk as u16);
            if !keep { events.push(Event::Key(name, false)); }
            keep
        });
        // GetAsyncKeyState tells the button itself, before Windows swaps them for the left hand.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        for (b, vk) in Button::ALL.into_iter().zip(if swapped { [VK_RBUTTON, VK_LBUTTON, VK_MBUTTON] } else { [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON] }) {
            if held.buttons & b.bit() == 0 || Some(b) == button || !all && down(vk) { continue; }
            held.buttons &= !b.bit();
            events.push(Event::Button(b, false));
        }
        if !events.is_empty() { self.send(&events); }
    }

    /// Shows RWSM's menu bar while the pointer is above the focused window, and keeps windows inside
    /// macOS's screen.
    pub(super) fn bar_loop(&self) {
        let (mut shown_until, mut last_fit) = (0, 0);
        // Since when the pointer rests at the screen's upper edge, and when it was last there.
        let mut edge = (0, 0);
        while self.running() {
            ms(40);
            if self.desktop_mode() { continue; }   // that shows macOS's own menu bar
            if self.state().large { self.separate(); } else if since(last_fit) > 1000 { last_fit = win::ticks(); self.fit_windows(); }
            let focused = self.focused.load(Relaxed);
            let k = self.compositor.scale();
            let mut p = POINT::default();
            unsafe { GetCursorPos(&mut p); }
            let area = work_area();
            let rect = (focused != 0).then(|| self.compositor.screen_rect(BASE | focused as u64)).flatten();
            let st = &mut *self.state();
            let now = win::ticks();
            let shown = st.bar.pid.is_some();
            let place = rect.zip(st.wins.get(&focused).filter(|w| w.is_app() && st.bar.h > 0 && st.bar.x1 > st.bar.x0)).and_then(|(r, w)| {
                let h = (st.bar.h as f32 * k).round() as i32;
                // Right above the window, while the pointer is there. A window at the top of the screen has
                // no room for it: the pointer resting at the very edge shows it over the window, but not
                // in passing on the way to the app's own toolbar.
                let room = r.top - area.top >= h;
                let top = if room { r.top - h } else { area.top };
                let width = w.at.w.min((((r.right - r.left) as f32 / k).round() as i32).max(1));
                let across = |right: i32| p.x >= r.left && p.x < right;
                let mut over = across(r.right) && if room { p.y >= top && p.y < r.top } else { p.y >= area.top && p.y <= area.top + 1 };
                if !room && over && !shown {
                    if since(edge.1) > 200 { edge.0 = now; }
                    edge.1 = now;
                    over = since(edge.0) >= 450;
                }
                over |= shown && across(r.left + (width as f32 * k).round() as i32) && p.y >= top && p.y < top + h;
                if over || st.wins.values().any(|w| w.from_bar) || since(self.bar_clicked.load(Relaxed)) < 600 { shown_until = now + 250; }
                let at = Rect { x: st.bar.x0, y: 0, w: width, h: st.bar.h };
                let offset = ((r.left as f32 / k).round() as i32 - st.bar.x0, (top as f32 / k).round() as i32);
                (now <= shown_until).then(|| (at, offset, Win { wid: BAR, pid: w.pid, layer: 25, at, raw: at, z: i32::MAX, identified: true, ..Default::default() }))
            });
            let close = |st: &mut State| { self.compositor.close(BASE | BAR as u64); st.wins.remove(&BAR); st.bar.pid = None; };
            let Some((at, offset, bar)) = place else { if shown { close(st); } continue };
            let same_app = st.bar.pid == Some(bar.pid);
            if same_app && st.bar.offset == offset && st.wins.get(&BAR).is_some_and(|b| b.at == at) { continue; }
            if shown && !same_app { close(st); }
            (st.bar.pid, st.bar.offset) = (Some(bar.pid), offset);
            st.wins.insert(BAR, bar);
            let menus: Vec<u32> = st.wins.values().filter(|w| w.from_bar).map(|w| w.wid).collect();
            for wid in std::iter::once(BAR).chain(menus) { self.sync(st, wid); }
        }
    }
}

impl Events for Streamer {
    fn mouse_move(&self, id: u64, x: i32, y: i32) {
        if self.state().steering() { return; }
        let Some((_, at)) = self.locate(id, x, y) else { return };
        let to = [absolute(self.state().screen, at)];
        // Right after a click or a key it usually goes through a menu: that counts as input.
        if since(self.last_press.load(Relaxed)) < 2500 { self.last_input.store(win::ticks(), Relaxed); }
        self.queue(&to);
    }

    fn button(&self, id: u64, button: u32, x: i32, y: i32, down: bool) {
        let Some(&button) = Button::ALL.get(button as usize) else { return };
        if self.window(id).is_none() { return; }
        if down && self.state().steering() { lock(&self.held).swallowed |= button.bit(); return; }
        self.release(false, None, Some(button));
        if !down {
            let held = &mut *lock(&self.held);
            if held.swallowed & button.bit() != 0 { held.swallowed &= !button.bit(); return; }
        }
        let Some((w, at)) = self.locate(id, x, y) else { return };
        if w.wid == BAR && down { self.bar_clicked.store(win::ticks(), Relaxed); }
        if down && !self.bring_forward(&w, Some(at)) { lock(&self.held).swallowed |= button.bit(); return; }
        let screen = {
            let st = &mut *self.state();
            // Around the red button.
            if down && button == Button::Left && w.is_app() && (0..90).contains(&x) && (0..44).contains(&y) { st.closed_by_user.insert(w.pid, win::ticks()); }
            st.screen
        };
        {
            let held = &mut *lock(&self.held);
            if down { held.buttons |= button.bit(); } else { held.buttons &= !button.bit(); }
        }
        self.send(&[absolute(screen, at), Event::Button(button, down)]);
    }

    fn scroll(&self, id: u64, x: i32, y: i32, sideways: f32, up: f32) {
        let Some((w, at)) = self.locate(id, x, y) else { return };
        self.release(false, None, None);
        if self.state().steering() || !self.bring_forward(&w, Some(at)) { return; }
        // The engine's tablet has one wheel, and macOS scrolls sideways with Shift: right is the wheel's down.
        let sideways = if up == 0.0 { -sideways } else { 0.0 };
        let (notches, shift) = {
            let held = &mut *lock(&self.held);
            let part = if sideways != 0.0 { &mut held.wheel.1 } else { &mut held.wheel.0 };
            *part += if sideways != 0.0 { sideways } else { up };
            let notches = part.trunc();
            *part -= notches;
            (notches as i32, sideways != 0.0 && !held.keys.contains_key("shift") && !held.keys.contains_key("shift_r"))
        };
        let mut events = vec![absolute(self.state().screen, at)];
        if notches != 0 {
            if shift { events.push(Event::Key("shift", true)); }
            events.extend((0..notches.abs()).map(|_| Event::Notch(notches > 0)));
            if shift { events.push(Event::Key("shift", false)); }
        }
        self.send(&events);
    }

    fn key(&self, id: u64, vk: u32, down: bool, repeat: bool) {
        let Some(name) = wid(id).and_then(|_| qcode(vk)) else { return };
        for _ in 0..200 { if !self.command_held.load(Relaxed) { break; } ms(5); }   // or a W would close the window
        // macOS repeats held keys itself: with Windows' repeats too, a held arrow ran on after its release.
        if down && repeat && lock(&self.held).keys.contains_key(name) { return; }
        self.release(false, Some(name), None);
        let command = {
            let held = &mut *lock(&self.held);
            if down { held.keys.insert(name, vk); } else { held.keys.remove(name); }
            held.keys.contains_key("meta_l") || held.keys.contains_key("meta_r")
        };
        if down && command && ["w", "q"].contains(&name) {
            let st = &mut *self.state();
            let front = st.real().filter(|w| w.is_app()).max_by_key(|w| w.z).map(|w| w.pid);
            if let Some(pid) = front { st.closed_by_user.insert(pid, win::ticks()); }
        }
        self.send(&[Event::Key(name, down)]);
    }

    fn close(&self, id: u64) {
        let Some(w) = self.window(id) else { return };
        if self.later(move |s| s.close(id)) { return; }
        if w.wid == DESKTOP {
            // Only the window: the Mac apps go on.
            self.release(true, None, None);
            self.desktop_hidden.store(true, Relaxed);
            self.sync_desktop(&mut self.state(), true);
            self.end_full_screen();
            return;
        }
        let screen = { let st = &mut *self.state(); st.closed_by_user.insert(w.pid, win::ticks()); st.screen };
        self.send(&[absolute(screen, (w.at.x + w.at.w / 2, w.at.y + 8)), CLICK_DOWN, CLICK_UP,
            Event::Key("meta_l", true), Event::Key("w", true), Event::Key("w", false), Event::Key("meta_l", false)]);
    }

    fn focus(&self, id: u64) {
        let Some(w) = self.window(id) else { return };
        self.release(false, None, None);
        if w.wid == DESKTOP || !w.is_app() { return; }
        self.focused.store(w.wid, Relaxed);
        self.focused_at.store(win::ticks(), Relaxed);
        // A press of the user's own does it, and one more click would make that a double click.
        if self.later(move |s| if s.focused.load(Relaxed) == w.wid { s.focus(id); }) { return; }
        if !w.bundle.is_empty() && !down(VK_LBUTTON) && !down(VK_RBUTTON) { self.bring_forward(&w, None); }
    }

    /// Sheets, popovers and menus go with their window.
    fn minimized(&self, id: u64, on: bool) {
        let st = &mut *self.state();
        let Some(w) = wid(id).and_then(|wid| st.wins.get_mut(&wid)).filter(|w| w.minimized != on) else { return };
        w.minimized = on;
        let menus: Vec<u32> = st.real().filter(|w| !w.is_app() && !w.from_bar).map(|w| w.wid).collect();
        for menu in menus { self.sync(st, menu); }
    }

    /// Another Windows app has the focus: RWSM's bar goes and an open Mac menu closes, or it would stay in
    /// front of that app.
    fn focus_lost(&self) {
        self.release(true, None, None);
        self.focused.store(0, Relaxed);
        let menu = self.state().real().any(|w| !w.is_app());
        if menu { self.send(&[Event::Key("esc", true), Event::Key("esc", false)]); }
    }

    /// Moved on Windows: the Mac window stays where it is.
    fn moved(&self, id: u64, x: i32, y: i32) {
        let Some(w) = self.window(id).filter(|w| w.is_app() && w.wid != DESKTOP) else { return };
        self.state().put(w.wid, (x, y));
    }

    fn resized(&self, id: u64, w: i32, h: i32) {
        if let Some(window) = self.window(id).filter(|w| w.wid != DESKTOP) { self.take_size(&window, w, h); }
    }

    fn resizing(&self, id: u64, edge: u32, by: (i32, i32), done: bool) {
        if let Some(w) = self.window(id) { self.pull_edge(&w, edge, by, done); }
    }

    fn fullscreen(&self, id: u64, on: bool) {
        let Some(w) = self.window(id) else { return };
        if w.wid == DESKTOP { if !on { self.end_full_screen(); } }
        else if w.is_app() { self.set_fullscreen(&w, on); }
    }

    fn hit_test(&self, id: u64, x: i32, y: i32) -> i32 {
        let Some(w) = self.window(id).filter(|w| w.wid != DESKTOP && w.at.w > 0 && w.at.h > 0) else { return HTCLIENT as i32 };
        let Some(f) = lock(&self.frames).get(&w.wid).cloned() else { return HTCLIENT as i32 };
        let f = lock(&f);
        let px = (x * f.w as i32 / w.at.w).clamp(0, f.w as i32 - 1);
        let py = (y * f.h as i32 / w.at.h).clamp(0, f.h as i32 - 1);
        if !w.is_app() { return HTCLIENT as i32; }
        // The yellow button would put the window in macOS's hidden Dock and the green one in a Space: both
        // are done on Windows. The red one is the app's.
        let near = |(cx, cy): (i32, i32)| (px - cx).pow(2) + (py - cy).pow(2) <= 81;
        if near(w.yellow) { return HTMINBUTTON as i32; }
        if near(w.green) { return HTMAXBUTTON as i32; }
        // The upper strip always moves the window, below it only where nothing is drawn.
        let caption = (0..52).contains(&y) && (80..w.at.w - 8).contains(&x) && (y < 24 || draggable(&f, px as usize, py as usize));
        if caption { HTCAPTION as i32 } else { HTCLIENT as i32 }
    }

    fn files_dropped(&self, id: u64, files: Vec<PathBuf>) {
        if let Some(w) = self.window(id) { self.open_files(w.bundle, files); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: u64 = BASE | 1;

    /// One app window at 100,100 (500 x 400), without the threads that would send the input.
    fn streamer() -> Arc<Streamer> {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let at = Rect { x: 100, y: 100, w: 500, h: 400 };
        s.state().wins.insert(1, Win { wid: 1, pid: 10, at, raw: at, yellow: (49, 26), green: (72, 26), ..Default::default() });
        s
    }
    fn sent(s: &Streamer) -> Vec<Event> { std::mem::take(&mut *lock(&s.queue)) }

    #[test]
    fn places_the_pointer() {
        assert_eq!([(0, 0), (1919, 1079), (-5, 5000)].map(|p| absolute((1920, 1080), p)), [Event::Move(0, 0), Event::Move(32767, 32767), Event::Move(0, 32767)]);
    }

    #[test]
    fn clicks_and_closes() {
        let s = streamer();
        s.button(ID, 0, 20, 20, true);
        s.button(ID, 0, 20, 20, false);
        let at = absolute((1920, 1080), (120, 120));
        assert_eq!(sent(&s), [at, CLICK_DOWN, at, CLICK_UP]);
        assert!(s.state().closed_by_user.contains_key(&10));   // near the red button
        s.close(ID);
        assert_eq!(sent(&s)[3..], [Event::Key("meta_l", true), Event::Key("w", true), Event::Key("w", false), Event::Key("meta_l", false)]);
        s.button(7, 0, 20, 20, true);   // not a streamed window
        assert_eq!(sent(&s), []);
    }

    #[test]
    fn never_clicks_what_is_in_front() {
        let s = streamer();
        let cover = |x, w| { let at = Rect { x, y: 0, w, h: 1080 }; Win { wid: 2, pid: 20, z: 1, at, raw: at, ..Default::default() } };
        // Partly covered: its title bar is clicked first, once.
        s.state().wins.insert(2, cover(400, 1520));
        s.button(ID, 0, 400, 200, true);
        let events = sent(&s);
        assert_eq!((events.len(), events[1], events[2]), (5, CLICK_DOWN, CLICK_UP));
        s.button(ID, 0, 400, 200, false);
        sent(&s);
        // Wholly covered: neither the press nor its release goes on.
        s.state().wins.insert(2, cover(0, 1920));
        s.raised_at.store(0, Relaxed);
        s.button(ID, 0, 200, 200, true);
        s.button(ID, 0, 200, 200, false);
        assert_eq!(sent(&s), []);
    }

    #[test]
    fn scrolls_whole_notches() {
        let s = streamer();
        s.scroll(ID, 10, 10, 0.0, 0.5);
        assert!(!sent(&s).iter().any(|e| matches!(e, Event::Notch(_))));
        s.scroll(ID, 10, 10, 0.0, 1.5);
        assert_eq!(sent(&s)[1..], [Event::Notch(true), Event::Notch(true)]);
        s.scroll(ID, 10, 10, 1.0, 0.0);
        assert_eq!(sent(&s)[1..], [Event::Key("shift", true), Event::Notch(false), Event::Key("shift", false)]);
    }

    #[test]
    fn moves_by_the_title_bar() {
        let s = streamer();
        assert_eq!(s.hit_test(ID, 49, 26), HTCLIENT as i32);   // no picture yet
        lock(&s.frames).insert(1, Arc::new(Mutex::new(Frame { w: 500, h: 400, px: [240, 240, 240, 255].repeat(500 * 400) })));
        assert_eq!([(49, 26), (72, 26), (20, 26), (200, 10), (200, 40), (200, 60), (495, 10)].map(|(x, y)| s.hit_test(ID, x, y) as u32),
            [HTMINBUTTON, HTMAXBUTTON, HTCLIENT, HTCAPTION, HTCAPTION, HTCLIENT, HTCLIENT]);
        s.moved(ID, 300, 50);
        assert_eq!(s.state().offsets[&10], (200, -50));
    }

    #[test]
    fn lets_go_of_keys() {
        let s = streamer();
        // Nobody holds F12 down on this PC: the next event finds that out.
        s.key(ID, 0x7b, true, false);
        s.key(ID, 0x7b, true, true);
        assert_eq!(sent(&s), [Event::Key("f12", true)]);
        s.focus_lost();
        assert_eq!(sent(&s), [Event::Key("f12", false)]);
    }
}
