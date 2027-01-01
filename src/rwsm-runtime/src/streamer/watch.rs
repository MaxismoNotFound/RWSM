//! Follows macOS's windows with a script that runs inside it, and signs macOS in or gets it going when it
//! doesn't come to its desktop.
use super::*;
use crate::log::{self, Level};
use crate::password::AutoLogin;
use crate::{child, password, qmp, runtime, screens, ssh, storage};
use std::io::Write;
use std::process::Stdio;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Instant;

const REPORTER: &str = include_str!("window-reporter.js");
const LOG: &str = "window-stream.log";

/// Says whether macOS is at its desktop, and starts the Dock and Finder there if they aren't running.
const PROBE: &str = r#"P=$(pgrep -x UserAccountUpdater | head -n 1); if [ -n "$P" ]; then printf 'UAU %s ' "$P"; ps -p "$P" -o etime=; elif [ "$(stat -f %Su /dev/console)" = rwsm ]; then pgrep -x Dock >/dev/null || launchctl kickstart gui/$(id -u)/com.apple.Dock.agent 2>/dev/null; pgrep -x Finder >/dev/null || launchctl kickstart gui/$(id -u)/com.apple.Finder 2>/dev/null; if pgrep -x Dock >/dev/null && pgrep -x Finder >/dev/null; then echo READY; else echo BOOTING; fi; elif [ "$(stat -f %Su /dev/console)" = root ] && L=$(pgrep -x loginwindow | tail -n 1) && [ -n "$L" ]; then printf 'LOGIN '; ps -p "$L" -o etime=; else echo BOOTING; fi"#;

/// Seconds from ps's etime: mm:ss, hh:mm:ss or days-hh:mm:ss.
fn elapsed_seconds(text: &str) -> Option<u64> {
    let (days, time) = text.trim().split_once('-').map_or((None, text.trim()), |(d, t)| (Some(d), t));
    let parts: Vec<u64> = time.split(':').map(|p| p.parse().ok().filter(|&n| n < 100_000)).collect::<Option<_>>()?;
    if !(2..=3).contains(&parts.len()) || days.is_some() && parts.len() != 3 || parts[1..].iter().any(|&n| n >= 60) { return None; }
    let days: u64 = days.map_or(Some(0), |d| d.parse().ok().filter(|&n| n < 100_000))?;
    Some(days * 86400 + parts.iter().fold(0, |sum, n| sum * 60 + n))
}

/// Ends a UserAccountUpdater that hangs, as setup does: once per process, and only if it still is one.
fn end_updater(pid: u32) -> String {
    let same = format!("[ \"$(ps -p {pid} -o comm=)\" = /System/Library/CoreServices/UserAccountUpdater ]");
    format!("{same} || exit 1; M=/private/var/run/rwsm-uau-{pid}.recovered; [ ! -e \"$M\" ] || exit 0; sudo -n touch \"$M\" || exit 1; \
        sudo -n pkill -TERM -x IndexSettings 2>/dev/null; sudo -n pkill -TERM -x languageassetd 2>/dev/null; \
        sudo -n kill -TERM {pid}; sleep 2; {same} && sudo -n kill -KILL {pid}; true")
}

/// The reporter's list, from the backmost window to the front one.
fn parse(list: &str) -> Vec<Win> {
    list.split(';').filter_map(|entry| {
        let f: Vec<&str> = entry.split('|').collect();
        let number = |i: usize| f.get(i)?.parse::<i32>().ok();
        let at = Rect { x: number(3)?, y: number(4)?, w: number(5)?, h: number(6)? };
        Some(Win {
            wid: f[0].parse().ok()?, pid: f[1].parse().ok()?, layer: number(2)?, at, raw: at, owner: f.get(7)?.to_string(),
            bundle: f.get(8).unwrap_or(&"").to_string(), parent: f.get(9).and_then(|p| p.parse().ok()), yellow: (49, 26), green: (72, 26), ..Default::default()
        })
    }).enumerate().map(|(z, w)| Win { z: z as i32, ..w }).collect()
}

/// The reporter's script. In desktop mode macOS keeps the wallpaper that the user chose.
fn script(desktop_mode: bool, size: &str) -> String { format!("var desktopMode = {desktop_mode}, usual = {:?}, large = {:?};\n{REPORTER}", size, format!("{}x{}", runtime::APP_DESKTOP.0, runtime::APP_DESKTOP.1)) }

/// When macOS goes silent: what its processes are doing, and the latest crash reports. Each part is short and ends by itself, because some may hang.
const SILENT: &str = r#"for P in WindowServer WallpaperAgent Dock osascript; do for I in $(pgrep -x $P | head -n 2); do echo "== $P: $(ps -o pid=,stat=,etime=,time= -p $I)"; sudo -n sample $I 1 -mayDie 2>/dev/null | head -c 60000; done; done
for F in $(sudo -n find ~/Library/Logs/DiagnosticReports /Library/Logs/DiagnosticReports -type f -mmin -30 2>/dev/null | tail -n 5); do echo "== $F"; sudo -n head -c 20000 "$F"; done; true"#;

impl Streamer {
    /// None: macOS doesn't answer, so nobody knows.
    fn at_desktop(&self) -> Option<bool> {
        // Never while setup owns macOS: this would compete with its first sign-in.
        if paths::setup_running(&self.root) || !paths::config(&self.root, "runtime-ready.json").exists() { return Some(false); }
        self.setup_known.store(false, Relaxed);
        if crate::vm::launch::pid(&self.root, crate::runtime::VM) == 0 { return Some(false); }
        let Some((0, state)) = ssh::exec(&self.root, PROBE, Duration::from_secs(15)) else { return None };
        match state.trim().split_once(' ') {
            Some(("UAU", rest)) => if let Some((Ok(pid), Some(age))) = rest.trim().split_once(' ').map(|(p, t)| (p.parse(), elapsed_seconds(t))) {
                if age >= 30 && self.updater_ended.swap(pid, Relaxed) != pid {
                    log::append(&self.root, LOG, &format!("Recovering stalled runtime UserAccountUpdater pid {pid}, running for {age} s\n"));
                    ssh::exec(&self.root, &end_updater(pid), Duration::from_secs(15));
                }
            },
            Some(("LOGIN", age)) => self.sign_in_again(elapsed_seconds(age).unwrap_or(0)),
            _ => return Some(state.trim() == "READY"),
        }
        Some(false)
    }

    /// macOS stays at its login window after its session ends (a logout): it signs in by itself only when it
    /// starts. So it is restarted, at most every 10 minutes.
    fn sign_in_again(&self, age: u64) {
        // Signing in by itself takes seconds, about 50 s once with a slow disk. Restarted too early it would start over forever.
        let last = self.login_restart.load(Relaxed);
        if age < 120 || last > 0 && since(last) < 600_000 { return; }
        self.login_restart.store(win::ticks(), Relaxed);
        let warn = |text: &str| log::both(&self.root, LOG, Level::Warn, "windows", text);
        // Without its automatic login macOS would come back to this window after every restart.
        match password::restore_auto_login(&self.root) {
            AutoLogin::Ready => log::append(&self.root, LOG, "Automatic login is set up in macOS\n"),
            AutoLogin::Restored => warn("Automatic login was missing in macOS; it is set up again\n"),
            AutoLogin::PasswordRejected => warn("macOS doesn't accept the password RWSM saved, so automatic login may fail; set a new password in RWSM's Settings\n"),
            AutoLogin::Unavailable => warn("Automatic login couldn't be checked in macOS\n"),
        }
        warn(&format!("Runtime at the login window for {age} s: restarting it to log in automatically\n"));
        ssh::exec(&self.root, "sync; sudo -n shutdown -r now", Duration::from_secs(15));
        self.wait(20);
    }

    pub(super) fn watch_loop(&self) {
        while self.running() {
            let there = self.at_desktop();
            if there == Some(true) {
                // The reporter asks to be replaced now and then: the windows stay meanwhile.
                while self.report() {}
                self.watching.store(false, Relaxed);
                self.setup_known.store(false, Relaxed);
                self.setup_active.store(false, Relaxed);
            } else { self.without_list(there); }
            std::thread::park_timeout(Duration::from_secs(2));
        }
        self.apply(None);
    }

    /// There is no list of windows. They only go when macOS has stopped or signed out for sure: until it answers again they stay with their last picture.
    fn without_list(&self, at_desktop: Option<bool>) { if at_desktop == Some(false) { self.apply(None); } }

    /// Runs one reporter. True when it wants a new one to go on.
    fn report(&self) -> bool {
        // SSH can answer before there is a session on the screen, and AppKit would hang there.
        let Some(mut command) = ssh::session(&self.root) else { return false };
        command.arg("test \"$(stat -f %Su /dev/console)\" = rwsm && exec osascript -l JavaScript -");
        let Ok(mut reporter) = child::spawn(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())) else { return false };
        let _ = reporter.stdin.take().unwrap().write_all(script(self.desktop_mode(), &runtime::Runtime::new(&self.root).resolution()).as_bytes());
        let lines = guest::lines(reporter.stdout.take().unwrap());
        *lock(&self.reporter) = Some(reporter);
        let (mut handover, mut reporting, mut list) = (false, false, String::new());
        while self.running() {
            // AppKit's first start from a hard disk takes long; after that something comes 20 times a second.
            match lines.recv_timeout(Duration::from_secs(if reporting { 15 } else { 120 })) {
                Ok(line) => {
                    reporting |= line == "K" || line.starts_with('W');
                    handover |= line == "R";
                    self.reported(&line, &mut list);
                }
                Err(RecvTimeoutError::Disconnected) => { handover |= self.new_reporter.swap(false, Relaxed); break }
                Err(RecvTimeoutError::Timeout) => {
                    log::both(&self.root, LOG, Level::Warn, "windows", "Window reporter stopped responding; reconnecting without restarting macOS\n");
                    self.background(|s| {
                        // RWSM pauses macOS itself when no app is open.
                        if runtime::Runtime::new(&s.root).status().state == runtime::State::Paused { return; }
                        let what = ssh::exec(&s.root, SILENT, Duration::from_secs(60)).map_or("macOS doesn't answer over SSH either".into(), |(_, out)| out);
                        log::append(&s.root, "macos-silent.log", &format!("The list of windows stopped.\n{what}\n"));
                    });
                    break;
                }
            }
        }
        if let Some(mut reporter) = lock(&self.reporter).take() { let _ = reporter.kill().and_then(|_| reporter.wait()); }
        handover && self.running()
    }

    fn reported(&self, line: &str, list: &mut String) {
        let show = |list: &str| if !self.setup_active() || self.setup_unhandled.load(Relaxed) { self.apply(Some(list)); };
        let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
        match (kind, rest) {
            ("S", size) => {
                let n: Vec<i32> = size.split(' ').map_while(|n| n.parse().ok()).collect();
                if let [w @ 1..=i32::MAX, h @ 1..=i32::MAX, ref bar @ ..] = n[..] {
                    let mut st = self.state();
                    st.screen = (w, h);
                    st.large = st.screen == runtime::APP_DESKTOP;
                    if let [bar @ 18..=44] = *bar { (st.bar.exact_h, st.bar.h) = (Some(bar), bar); }
                }
                if !self.watching.swap(true, Relaxed) { self.background(|s| s.after_connecting()); }
            }
            ("C", code) => {
                let text = String::from_utf8_lossy(&crate::guest::from_base64(code)).into_owned();
                // Text that came from Windows comes back.
                if std::mem::replace(&mut *lock(&self.clipboard), text.clone()) != text {
                    if let Some(give) = self.on_clipboard.get() { give(text); }
                }
            }
            ("A", active) => {
                let active = active == "1";
                self.setup_known.store(true, Relaxed);
                if self.setup_active.swap(active, Relaxed) != active {
                    if active { self.apply(None); } else if !list.is_empty() { self.apply(Some(list)); }
                }
            }
            ("W", new) => { *list = new.into(); show(list); }
            // Again, so that windows no longer in it finish closing.
            ("K", _) => show(list),
            _ => {}
        }
    }

    /// Brings the Windows windows in line with macOS's list. None: macOS is gone, and its windows with it.
    pub(super) fn apply(&self, list: Option<&str>) {
        let seen = parse(list.unwrap_or(""));
        let st = &mut *self.state();
        st.launching.retain(|app| !seen.iter().any(|w| guest::is_app_of(app, w)));
        if self.desktop_mode() {
            st.desktop_apps = seen.iter().filter(|w| w.is_app() && !w.owner.is_empty()).map(|w| w.owner.clone()).collect();
            self.sync_desktop(st, list.is_some());
            return;
        }
        if list.is_some() {
            // While this changes, the screen can show the new order before the list does (see `capture`).
            let stack = seen.iter().map(|w| (w.wid, w.z, w.at, w.parent)).collect();
            if stack != st.stack { st.stack = stack; self.stack_changed.store(win::ticks(), Relaxed); self.wake_capture(); }
            self.lists.fetch_add(1, Relaxed);
            self.quit_closed_apps(st, &seen);
        }
        // For about 100 ms while macOS switches apps, it can report no windows or not all of them; closing
        // them for that made every switch flicker. Menus go at once, or the dark desktop shows in them.
        let mut gone = Vec::new();
        for w in st.wins.values_mut().filter(|w| w.wid != BAR) {
            if seen.iter().any(|s| s.wid == w.wid) { w.missing = 0; continue; }
            w.missing += 1;
            if list.is_none() || !w.is_app() || w.missing >= 3 { gone.push(w.wid); }
        }
        for wid in gone { self.compositor.close(BASE | wid as u64); st.wins.remove(&wid); }
        for w in seen {
            if st.wins.contains_key(&w.wid) { self.changed(st, w); } else { self.opened(st, w); }
        }
        if list.is_some() {
            self.restack(st);
            self.leave_native_fullscreen(st);
        }
    }

    /// Closing an app's last window quits it, as in Windows. Only when the user closed it: Xcode closes its
    /// welcome window before the next one opens.
    fn quit_closed_apps(&self, st: &mut State, seen: &[Win]) {
        let now = win::ticks();
        let has_window = |pid: u32| seen.iter().any(|w| w.is_app() && w.pid == pid);
        for w in st.wins.values().filter(|w| w.is_app() && w.owner != "Finder" && w.bundle != "com.apple.finder" && !has_window(w.pid)) {
            if st.closed_by_user.get(&w.pid).is_some_and(|&t| since(t) <= 10_000) { st.emptied.entry(w.pid).or_insert(now); }
        }
        st.closed_by_user.retain(|_, t| since(*t) <= 60_000);
        let offsets = &mut st.offsets;
        st.emptied.retain(|&pid, t| {
            if has_window(pid) { return false; }
            if since(*t) <= 2500 { return true; }
            self.background(move |s| { s.quick(&format!("kill -TERM {pid}"), 15); });
            offsets.remove(&pid);
            false
        });
    }

    fn opened(&self, st: &mut State, mut w: Win) {
        // Menus that hang from the menu bar whose strip is shown (moving along it opens the next one without
        // a click), their submenus, and whatever comes right after a click on the strip, belong under it.
        if !w.is_app() && st.bar.pid == Some(w.pid)
            && (w.at.y <= st.bar.h + 12 || st.wins.values().any(|o| o.from_bar) || since(self.bar_clicked.load(Relaxed)) < 3000) {
            w.from_bar = true;
            w.trim = self.bar_menu_trim(st, &w);
        }
        // A normal window that opens inside another of its app, hanging from its toolbar, is a list of it
        // (Safari's address suggestions). As a window of its own it took the focus and a click. Not one
        // that macOS says is attached to nothing: Finder's second window opens just inside the first.
        if w.layer == 0 && !w.from_bar && w.parent != Some(0) {
            let r = w.at;
            w.popup = st.wins.values().filter(|o| o.wid != BAR && o.pid == w.pid && o.layer == 0).any(|o| {
                let o = o.at;
                r.x >= o.x - 2 && r.y >= o.y && r.x + r.w <= o.x + o.w + 2 && r.y + r.h <= o.y + o.h + 2
                    && r.y - o.y <= 140 && 2 * r.w as i64 * (r.h as i64) < o.w as i64 * o.h as i64
            });
            if w.popup { w.layer = POPUP; }
        }
        let wid = w.wid;
        if w.bundle == "com.apple.iphonesimulator" && w.is_app() { self.tune_simulators(); }
        st.wins.insert(wid, w);
        self.sync(st, wid);
    }

    /// macOS 26's menus start right below the menu bar and have no margin; only macOS 27's need their
    /// picture looked at.
    fn bar_menu_trim(&self, st: &State, w: &Win) -> Option<[i32; 4]> { (w.from_bar && st.bar.h > 0 && w.raw.y >= st.bar.h - 4).then_some([0; 4]) }

    fn changed(&self, st: &mut State, new: Win) {
        let trim = self.bar_menu_trim(st, &Win { from_bar: st.wins[&new.wid].from_bar, ..new.clone() });
        let placed = st.placed == Some(new.wid);
        let w = st.wins.get_mut(&new.wid).unwrap();
        if w.raw != new.raw { (w.raw, w.trim) = (new.raw, trim); }
        let at = trimmed(w.raw, w.trim.unwrap_or_default());
        let moved = w.at != at;
        let resized = [w.at.w != at.w, w.at.h != at.h];
        for (time, resized) in w.sized.iter_mut().zip(resized) { if resized { *time = win::ticks(); } }
        // An app window's new size comes with its picture (Streamer::present), or its frame and what is in it
        // would differ meanwhile.
        let waits = placed || w.is_app() && resized.contains(&true) && lock(&self.frames).contains_key(&new.wid);
        (w.at, w.z, w.parent) = (at, new.z, new.parent);
        if !w.popup { w.layer = new.layer; }
        if moved { w.changed = win::ticks(); }
        // An app still starting has no id yet: its taskbar button takes the icon and place once it comes.
        let named = w.bundle.is_empty() && !new.bundle.is_empty();
        if named { (w.bundle, w.identified) = (new.bundle, false); }
        if moved && !waits || named { self.sync(st, new.wid); }
    }

    /// When macOS brings another app to the front itself, Windows follows, or the window macOS now covers
    /// stays on top with parts frozen. Not while a switch made on Windows is still on its way to macOS.
    fn restack(&self, st: &mut State) {
        let mut order: Vec<&Win> = st.wins.values().filter(|w| w.wid != BAR && w.is_app() && !w.from_bar && w.identified && w.missing == 0).collect();
        order.sort_by_key(|w| w.z);
        let order: Vec<u32> = order.iter().map(|w| w.wid).collect();
        if order == st.order { return; }
        // Before it is taken as passed on: a later list tries again.
        if since(self.focused_at.load(Relaxed)) < 1500 || since(self.raised_at.load(Relaxed)) < 1500 { return; }
        st.order = order;
        self.compositor.restack(st.order.iter().map(|&w| BASE | w as u64).collect(), true);
    }

    /// Answers the Setup Assistant that macOS opens again after an update, on the screens RWSM knows.
    /// It is never ended by force: that would sign the user out.
    pub(super) fn setup_assistant_loop(&self) {
        let picture = storage::temp_folder().join("rwsm-setup-guard.ppm");
        let qmp = qmp::Client::new(self.root.join("runtime\\reims-ctl\\vms\\rwsm-default\\qmp.sock"));
        let (mut previous, mut unknown_since) = (None, None);
        while self.running() {
            if !self.watching() || !self.setup_active() {
                (previous, unknown_since) = (None, None);
                self.setup_unhandled.store(false, Relaxed);
                ms(500);
                continue;
            }
            // Another screen is shown to the user after 20 s, with the app windows.
            if unknown_since.get_or_insert_with(Instant::now).elapsed().as_secs() > 20 && !self.setup_unhandled.swap(true, Relaxed) {
                // One that the login window didn't start (macOS opened it again at sign-in) can be closed and
                // leaves the session alone. The login window's own is only told not to come back next time.
                self.quick("defaults delete com.apple.loginwindow MiniBuddyLaunch 2>/dev/null; \
                    P=$(pgrep -f 'Setup Assistant.app/Contents/MacOS/Setup Assistant$'); \
                    [ -f /var/db/.AppleSetupDone ] && [ -n \"$P\" ] && kill -TERM $P; true", 15);
            }
            let screen = qmp.screendump(&picture).ok().and_then(|_| screens::Picture::from_ppm(&std::fs::read(&picture).ok()?));
            let found = screen.and_then(|p| screens::recognize(&p)).filter(|f| f.step.clickable());
            let step = found.as_ref().map(|f| f.step);
            if step.is_some() { unknown_since = None; self.setup_unhandled.store(false, Relaxed); }
            // Seen twice in a row: it isn't sliding in any more.
            if let Some(f) = found.filter(|_| step == previous && self.setup_active() && self.watching()) {
                qmp.click(f.x, f.y);
                previous = None;
                ms(2500);
            } else {
                previous = step;
                ms(1000);
            }
        }
    }
}

/// A window without its see-through margins.
pub(super) fn trimmed(r: Rect, [l, t, right, bottom]: [i32; 4]) -> Rect { Rect { x: r.x + l, y: r.y + t, w: r.w - l - right, h: r.h - t - bottom } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_run_times() {
        assert_eq!([" 03:01\n", "01:02:03", "2-00:00:01"].map(elapsed_seconds), [Some(181), Some(3723), Some(172801)]);
        for bad in ["bad", "00:99", "", "5", "1-02:03", "1:2:3:4", "-1:00"] { assert_eq!(elapsed_seconds(bad), None, "{bad}"); }
    }

    #[test]
    fn reads_window_lists() {
        let wins = parse("5|100|0|10|-20|800|600|Safari|com.apple.Safari|0;6|100|101|20|30|50|60|Safari|com.apple.Safari|5;7|1|0|1|2|3;8|200|3|0|0|40|40|New App||");
        assert_eq!(wins.iter().map(|w| (w.wid, w.z, w.parent, w.is_app())).collect::<Vec<_>>(), [(5, 0, Some(0), true), (6, 1, Some(5), false), (8, 2, None, true)]);
        assert_eq!((wins[0].at, &wins[2].owner[..], &wins[2].bundle[..]), (Rect { x: 10, y: -20, w: 800, h: 600 }, "New App", ""));
        assert!(parse("").is_empty());
        assert_eq!(trimmed(wins[0].at, [1, 2, 3, 4]), Rect { x: 11, y: -18, w: 796, h: 594 });
    }

    /// The lists as macOS sends them, without macOS or Windows windows: the compositor isn't started.
    #[test]
    fn follows_the_lists() {
        let s = Streamer::new(std::env::temp_dir().join("rwsm-no-such-runtime"), Arc::new(Compositor::new()));
        let count = || s.window_count();
        s.state().launching.insert("a.b".into());
        let one = "5|100|0|10|60|800|600|App|a.b|0";
        s.apply(Some(one));
        assert!(count() == 1 && !s.launching());
        // Inside its app's window, from the toolbar: a list of it.
        s.apply(Some(&format!("{one};6|100|0|100|110|300|200|App|a.b|5")));
        let list = s.state().wins[&6].clone();
        assert!(list.popup && !list.is_app());
        s.apply(Some(one));
        assert_eq!(count(), 1);   // a menu goes at once
        // The same place, but attached to nothing: a window of its own (Finder's second one).
        s.apply(Some(&format!("{one};7|100|0|100|110|300|200|App|a.b|0;8|100|0|120|120|300|200|App|a.b|")));
        assert!(s.state().wins[&7].is_app() && !s.state().wins[&8].is_app());   // of the last macOS didn't say
        s.apply(Some(one));
        for _ in 0..2 { s.apply(Some(one)); }
        assert_eq!(count(), 1);
        s.apply(Some(""));
        s.apply(Some(""));
        assert_eq!(count(), 1);   // an app's window after three lists
        s.apply(Some(""));
        assert_eq!(count(), 0);
        s.apply(Some(one));
        s.without_list(None);
        assert_eq!(count(), 1);   // macOS doesn't answer: its windows stay
        s.without_list(Some(false));
        assert_eq!(count(), 0);
        // A new order that comes right after a switch made on Windows waits, and isn't forgotten.
        let two = |a, b| format!("{a}|100|0|10|60|800|600|App|a.b|0;{b}|200|0|20|70|800|600|Other|c.d|0");
        s.apply(Some(&two(5, 6)));
        for w in s.state().wins.values_mut() { w.identified = true; }
        s.apply(Some(&two(5, 6)));
        let before = s.state().order.clone();
        s.focused_at.store(win::ticks(), Relaxed);
        let swapped = "6|200|0|20|70|800|600|Other|c.d|0;5|100|0|10|60|800|600|App|a.b|0";
        s.apply(Some(swapped));
        assert!(before.len() == 2 && s.state().order == before);
        s.focused_at.store(0, Relaxed);
        s.apply(Some(swapped));
        assert!(s.state().order.iter().eq(before.iter().rev()));
        let mut list = String::new();
        s.reported("S 1512 982 33", &mut list);
        let st = s.state();
        assert_eq!((st.screen, st.bar.h), ((1512, 982), 33));
    }
}
