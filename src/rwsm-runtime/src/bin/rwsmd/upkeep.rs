//! What the service does by itself: starts macOS with Windows, pauses it when no Mac app is open, mends a
//! lost GPU, gives disk space back, and adds apps that macOS got without RWSM.
use crate::{desktop, every, open_manager, service, Service};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::{self, sleep};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use rwsm_runtime::graphics::{self, Action, Fault};
use rwsm_runtime::log::Level;
use rwsm_runtime::metal::{Done, Fitting};
use rwsm_runtime::runtime::{State, VM};
use rwsm_runtime::{diagnostics, host, paths, ssh, vm, win};

const SECOND: Duration = Duration::from_secs(1);
const MINUTE_MS: u64 = 60_000;

pub fn start() {
    // Never while macOS boots right after the start. Updates install only while macOS is stopped.
    thread::spawn(|| {
        sleep(180 * SECOND);
        every(600 * SECOND, || { let s = service(); s.updater.tick(s.runtime.pid() == 0 && !s.busy()); });
    });
    thread::spawn(|| {
        let s = service();
        sleep(3 * SECOND);
        // Only a runtime whose setup finished; the rest belongs to setup.
        if s.flag("auto-start") && s.flag("runtime-ready.json") && s.runtime.installed() {
            if let Err(e) = s.runtime.ensure_running() { s.note(Level::Error, "runtime", &format!("macOS didn't start with Windows: {e}")); }
        }
        every(3 * SECOND, || service().usb.tick());
        // Each second, so RWSM goes at once when it has nothing left to do; the rest every fifth. In one
        // thread, so it never goes in the middle of a restart or of compacting.
        let (mut upkeep, mut leaving, mut seconds) = (Upkeep::default(), Leaving::default(), 0u32);
        every(SECOND, move || {
            seconds = seconds.wrapping_add(1);
            leave(service(), &mut leaving);
            if seconds % 5 == 0 { upkeep.tick(service()); }
        });
    });
    // On its own: the message waits for the user.
    let mut told = String::new();
    every(SECOND, move || tell_panic(service(), &mut told));
    every(20 * SECOND, || {
        let s = service();
        s.scanning.store(true, Relaxed);
        add_new_apps(s);
        s.scanning.store(false, Relaxed);
    });
}

/// After a kernel panic of macOS: saves a report and shows where it is. `told`: the panic that was shown last.
fn tell_panic(s: &Service, told: &mut String) {
    let file = vm::dir(&s.root, VM).join(vm::launch::PANIC);
    let Ok(text) = fs::read_to_string(&file) else { return };
    if text == *told { return; }
    let saved = diagnostics::export(&s.root);
    s.note(Level::Error, "macos", &format!("macOS had a kernel panic. Report: {}\n{text}", saved.as_ref().map_or("not saved".into(), |f| f.display().to_string())));
    desktop::tell(&panic_message(&text, saved.as_deref()));
    // Only now: if RWSM ended before the user saw it, the next start shows it. A newer one gets its own message.
    if fs::read_to_string(&file).is_ok_and(|now| now == text) { let _ = fs::rename(&file, s.root.join("logs\\macos-panic-last.txt")); }
    *told = text;
}

/// `text`: the time, then macOS's own words.
fn panic_message(text: &str, report: Option<&Path>) -> String {
    let mut lines = text.lines();
    let (when, what) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
    let report = report.map_or("RWSM couldn't save a report. Save one in Settings.".into(), |f| format!("A report with the logs was saved here:\n{}", f.display()));
    format!("macOS crashed (kernel panic) on {when}. Work that wasn't saved in Mac apps may be lost.\n\n{report}\n\n{}", what.chars().take(300).collect::<String>())
}

/// What decides whether the service stays.
#[derive(Clone, Copy, Default)]
struct Now {
    window: bool,
    macos_up: bool,
    /// Mac windows on the Windows desktop.
    apps: usize,
    busy: bool,
    /// Asked for and not shown yet.
    launching: bool,
    /// Settings > Close completely.
    stop_too: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Leave { Stay, StopMacos, Exit }

/// The service goes when RWSM's window is closed and macOS is off; with Settings > Close completely it shuts
/// macOS down for that once no Mac app is open. Not before it was used: a start with Windows has no window.
#[derive(Default)]
struct Leaving { opened: bool, ran: bool, unused: u32 }

impl Leaving {
    fn check(&mut self, n: Now) -> Leave {
        self.opened |= n.window || n.apps > 0;
        self.ran |= n.macos_up;
        let off = !n.macos_up && (self.opened || self.ran);
        let stop = n.macos_up && n.stop_too && self.opened && n.apps == 0;
        if n.window || n.busy || n.launching || !(off || stop) { self.unused = 0; return Leave::Stay; }
        if off { return Leave::Exit; }
        // Five seconds: an app may close one window before it opens the next.
        self.unused += 1;
        if self.unused < 5 { return Leave::Stay; }
        self.unused = 0;
        Leave::StopMacos
    }
}

fn leave(s: &Service, leaving: &mut Leaving) {
    let apps = s.streamer.window_count();
    if apps > 0 { s.launched_at.store(0, Relaxed); }
    let asked = s.launched_at.load(Relaxed);
    let now = Now {
        window: !desktop::managers().is_empty(),
        macos_up: s.runtime.pid() != 0,
        apps,
        busy: s.busy() || s.updater.to_json()["installing"] == true,
        launching: asked != 0 && win::ticks().saturating_sub(asked) < 3 * MINUTE_MS,
        // Settings > Free up space runs after the last app; RWSM leaves when that is done.
        stop_too: s.flag("quit-on-close") && s.flag("runtime-ready.json")
            && !compact_requested(&fs::read_to_string(paths::config(&s.root, "compact-pending")).unwrap_or_default()),
    };
    match leaving.check(now) {
        Leave::Stay => {}
        // The next look finds macOS off, unless the user came back.
        Leave::StopMacos => {
            let _ = s.runtime.resume();   // a paused macOS can't be asked to shut down
            if let Err(e) = s.stop_macos() { s.note(Level::Warn, "runtime", &format!("macOS didn't shut down after RWSM was closed: {e}")); }
        }
        Leave::Exit => {
            s.note(Level::Info, "rwsm", "RWSM's window is closed and macOS is off: RWSM stops");
            desktop::quit();
        }
    }
}

/// `quiet_ms`: since anything was last sent to macOS.
fn idle(running: bool, desktop_ready: bool, windows: usize, busy: bool, quiet_ms: u64) -> bool {
    running && desktop_ready && windows == 0 && !busy && quiet_ms > 3 * MINUTE_MS
}

/// Settings > Free up space writes exactly this; older versions left other text there.
fn compact_requested(marker: &str) -> bool { marker.trim_end_matches(['\r', '\n']) == "asked" }

/// Times are win::ticks(); 0 is "not now".
#[derive(Default)]
struct Upkeep { paused_at: u64, idle_since: u64, gpu_checked: u64, driver_checked: u64, fitting: Fitting, memory_checked: u64, leaking: u32, stop_failed: u32, compact_tries: u32, was_up: bool }

impl Upkeep {
    fn tick(&mut self, s: &Service) {
        let state = s.runtime.status().state;
        let now = win::ticks();
        // Settings > Appearance: once each time macOS comes up or wakes.
        let up = state == State::Running && s.streamer.desktop_ready() && s.flag("runtime-ready.json");
        if up && !self.was_up { s.streamer.sync_appearance(); }
        self.was_up = up;
        if state != State::Paused { self.paused_at = 0; }
        // Settings > Free memory when idle: a pause keeps macOS's memory. Ten minutes after its last use.
        if self.paused_at != 0 && now - self.paused_at > 7 * MINUTE_MS && s.flag("idle-shutdown") && !s.busy() {
            self.paused_at = 0;
            let _ = s.runtime.resume();
            let _ = s.stop_macos();
            return;
        }
        if state != State::Running { (self.leaking, self.idle_since) = (0, 0); return; }
        if self.mend_gpu(s, now) || self.fit_driver(s, now) || self.stop_leak(s, now) { return; }
        self.rest(s, now);
    }

    /// The GPU lost its device (AMD's integrated GPUs, some Radeon cards). Every window
    /// stays black and nothing makes the device again, so macOS is restarted once on the GPU; a second
    /// loss within a day switches to compatible graphics.
    fn mend_gpu(&mut self, s: &Service, now: u64) -> bool {
        if now - self.gpu_checked < 15_000 || s.busy() || s.runtime.graphics() != graphics::GPU { return false; }
        self.gpu_checked = now;
        if s.runtime.gpu_fault() != Some(Fault::DeviceLost) { return false; }
        let file = paths::config(&s.root, "gpu-lost");
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs() as i64);
        let (losses, new) = graphics::count_loss(&fs::read_to_string(&file).unwrap_or_default(), time, s.runtime.pid());
        if let Some(text) = new {
            self.stop_failed = 0;
            let _ = fs::write(file, text);
            s.note(Level::Error, "graphics", &format!("graphics: the GPU lost its device ({losses} in a day)"));
        }
        // AMD's integrated GPUs lost it again after every restart in every report.
        let amd_integrated = s.gpu().vendor_id == 0x1002 && s.gpu().vulkan_integrated;
        let mut action = if amd_integrated { Action::UseCompatible } else { graphics::action(Fault::DeviceLost, losses) };
        if s.stop_macos().is_err() {
            self.stop_failed += 1;
            if self.stop_failed < 3 { return true; }   // asked again at the next check
            action = Action::UseCompatible;   // macOS hangs: changing the graphics ends it by force, before memory runs out
        }
        let start = || if let Err(e) = s.runtime.ensure_running() { s.note(Level::Error, "runtime", &format!("macOS didn't start again: {e}")); };
        match action {
            Action::RestartOnGpu => start(),
            Action::UseCompatible if s.runtime.set_graphics(graphics::COMPATIBLE, &|| {}).is_ok() => {
                s.runtime.record_fallback(Fault::DeviceLost);
                start();
            }
            // Not left running on a lost device, whose memory only grows. The next app starts it again.
            _ => s.note(Level::Error, "graphics", "graphics: macOS shut down: the GPU keeps losing its device"),
        }
        true
    }

    /// A macOS update brought a Metal driver that RWSM's extension doesn't know. RWSM's window says so when the GPU can't be used.
    fn fit_driver(&mut self, s: &Service, now: u64) -> bool {
        if now - self.driver_checked < 5_000 || s.busy() || !s.flag("runtime-ready.json") { return false; }
        self.driver_checked = now;
        let done = self.fitting.look(&s.runtime, s.streamer.window_count() == 0 && !s.streamer.launching());
        if done == Done::GaveUp { open_manager(); }
        done != Done::Nothing
    }

    /// The engine's own memory grows without end (the GPU library after a loss): macOS is shut down while it still
    /// can be. Windows ending the engine when memory ran out damaged the macOS disk.
    fn stop_leak(&mut self, s: &Service, now: u64) -> bool {
        if now - self.memory_checked < 15_000 { return false; }
        self.memory_checked = now;
        let used = s.runtime.status().private_mb;
        self.leaking = if graphics::memory_runaway(used, host::memory().0 >> 20) { self.leaking + 1 } else { 0 };
        if self.leaking < 2 || s.busy() { return false; }
        self.leaking = 0;
        s.note(Level::Error, "runtime", &format!("runtime: the engine uses {used} MB of its own memory; macOS shut down before Windows runs out"));
        let _ = s.stop_macos();
        true
    }

    /// Pauses macOS (no CPU used, apps open at once) after a few minutes without a Mac app.
    fn rest(&mut self, s: &Service, now: u64) {
        let busy = || s.busy() || s.scanning.load(Relaxed) || s.streamer.launching();
        let idle = idle(true, s.streamer.desktop_ready(), s.streamer.window_count(), busy(), now.saturating_sub(ssh::LAST_ACTIVITY.load(Relaxed)))
            && s.flag("runtime-ready.json") && !s.flag("no-autopause");
        if !idle { self.idle_since = 0; return; }
        if self.idle_since == 0 { self.idle_since = now; }
        if now - self.idle_since <= 3 * MINUTE_MS { return; }
        self.idle_since = 0;
        let asked = paths::config(&s.root, "compact-pending");
        if compact_requested(&fs::read_to_string(&asked).unwrap_or_default()) {
            self.compact_tries += 1;
            if self.compact_tries <= 3 { return compact(s, &busy); }
            let _ = fs::remove_file(asked);   // it didn't work three times
            self.compact_tries = 0;
        }
        if s.runtime.pause().is_ok() { self.paused_at = win::ticks(); }
    }
}

/// Settings > Free up space: gives what macOS has free on its disk back to Windows.
fn compact(s: &Service, busy: &dyn Fn() -> bool) {
    let opened = s.opened.load(Relaxed);
    // Zeros take no space only where the engine says so; elsewhere they would make the disk its full size.
    let zeros_free = s.runtime.qmp().execute(r#"{"execute":"query-block"}"#, 5 * SECOND)
        .is_ok_and(|r| r.replace(' ', "").contains(r#""detect_zeroes":"on""#));
    const THERE: &str = "Library/Caches/RWSM/rwsm-shrink.sh";
    if zeros_free && ssh::copy_in(&s.root, &s.root.join("src\\rwsm-guest\\agent\\rwsm-shrink.sh"), THERE) {
        ssh::exec(&s.root, &format!("zsh ~/{THERE}"), 2400 * SECOND);
    }
    // The user came back meanwhile.
    if s.opened.load(Relaxed) != opened || !s.streamer.desktop_ready() || s.streamer.window_count() != 0 || busy() { return; }
    if let Err(e) = s.stop_macos() { return s.note(Level::Warn, "runtime", &format!("the disk wasn't compacted: {e}")); }
    if zeros_free {
        match s.runtime.compact() {
            Ok((before, after)) => {
                let _ = fs::remove_file(paths::config(&s.root, "compact-pending"));
                let _ = fs::write(paths::config(&s.root, "compact-last"), format!("{} MB -> {} MB\n", before >> 20, after >> 20));
            }
            Err(e) => s.note(Level::Warn, "runtime", &format!("the disk wasn't compacted: {e}")),
        }
    }
    let _ = s.runtime.ensure_running();
}

/// Always offered, besides what is in /Applications.
const ALWAYS: [(&str, &str); 6] = [
    ("com.apple.Safari", "/Applications/Safari.app"), ("com.apple.AppStore", "/System/Applications/App Store.app"),
    ("com.apple.finder", "/System/Library/CoreServices/Finder.app"), ("com.apple.systempreferences", "/System/Applications/System Settings.app"),
    ("com.apple.Console", "/System/Applications/Utilities/Console.app"), ("com.apple.DiskUtility", "/System/Applications/Utilities/Disk Utility.app"),
];

fn listed(out: &str) -> Vec<(&str, &str)> { out.lines().filter_map(|l| l.strip_prefix("APP|")?.split_once('|')).filter(|(id, _)| !id.is_empty()).collect() }

/// Apps the App Store or an installer inside macOS put there join the library and the Start menu.
/// Those the user took off the library stay off.
fn add_new_apps(s: &Service) {
    if !s.streamer.watching() || s.streamer.setup_active() || s.installer.busy() || !s.flag("runtime-ready.json") { return; }
    let Some((0, out)) = s.streamer.quietly("(setopt null_glob; for a in /Applications/*.app /Applications/*/*.app; do [ -L \"$a\" ] && continue; \
        i=$(defaults read \"$a/Contents/Info\" CFBundleIdentifier 2>/dev/null) && echo \"APP|$i|$a\"; done; echo \"MACOS|$(sw_vers -productVersion)\") 2>/dev/null; true", 30) else { return };
    if let Some(version) = out.lines().find_map(|l| l.strip_prefix("MACOS|")) {   // for Settings, also while macOS is off
        let file = paths::config(&s.root, "macos-version");
        if fs::read_to_string(&file).unwrap_or_default() != version { let _ = fs::write(file, version); }
    }
    let there = listed(&out);
    let apps = s.apps();   // held while the file is read and written: removing an app adds to it
    let file = paths::config(&s.root, "hidden-apps.txt");
    let saved = fs::read_to_string(&file).unwrap_or_default();
    let before: Vec<&str> = saved.lines().filter(|l| !l.is_empty()).collect();
    // One that has gone from macOS may come back later and is then shown again. Apple's stay in macOS.
    let hidden: Vec<&str> = before.iter().copied().filter(|h| h.starts_with("com.apple.") || there.iter().any(|(id, _)| id == h)).collect();
    if hidden.len() != before.len() { let _ = fs::write(file, hidden.iter().map(|h| format!("{h}\n")).collect::<String>()); }
    let known: HashSet<String> = apps.apps().iter().map(|a| a.id.clone()).collect();
    drop(apps);
    // One at a time; the others at the next look.
    ALWAYS.iter().copied().chain(there).filter(|(id, _)| !hidden.contains(id) && !known.contains(*id)).any(|(_, path)| s.installer.add_builtin(path, false).is_some());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_message_says_when_what_and_where_the_report_is() {
        let text = "2026-12-31 12:11:40\npanic(cpu 2 caller 0x1): pmap_recycle_page: page 0x1000 is referenced\nPanicked task\n";
        let shown = panic_message(text, Some(Path::new("C:\\r.txt")));
        assert!(shown.contains("on 2026-12-31 12:11:40.") && shown.contains("C:\\r.txt") && shown.ends_with("is referenced"), "{shown}");
        assert!(panic_message("", None).contains("couldn't save a report"));
    }

    #[test]
    fn rests_only_when_nothing_is_going_on() {
        assert!(idle(true, true, 0, false, 180_001));
        for not in [idle(false, true, 0, false, 180_001), idle(true, false, 0, false, 180_001), idle(true, true, 1, false, 180_001), idle(true, true, 0, true, 180_001), idle(true, true, 0, false, 180_000)] { assert!(!not); }
        assert!(compact_requested("asked\r\n") && compact_requested("asked") && !compact_requested("") && !compact_requested("1\n") && !compact_requested("asked before"));
    }

    #[test]
    fn leaves_when_closed_and_nothing_is_left() {
        let run = |l: &mut Leaving, n: Now, times| (0..times).map(|_| l.check(n)).last().unwrap();
        let off = Now::default();
        let up = Now { macos_up: true, ..off };
        // Just started: by itself it stays.
        assert_eq!(run(&mut Leaving::default(), off, 9), Leave::Stay);
        // Window closed while macOS is off: at once.
        let mut l = Leaving::default();
        assert_eq!((l.check(Now { window: true, ..off }), l.check(off)), (Leave::Stay, Leave::Exit));
        // macOS stays up without the setting, and RWSM goes once it is off.
        let mut l = Leaving::default();
        l.check(Now { window: true, ..up });
        assert_eq!((run(&mut l, up, 9), l.check(off)), (Leave::Stay, Leave::Exit));
        // With the setting: macOS is shut down after five seconds without window or app.
        let stop = Now { stop_too: true, ..up };
        let mut l = Leaving::default();
        l.check(Now { window: true, ..stop });
        assert_eq!((run(&mut l, stop, 4), l.check(stop)), (Leave::Stay, Leave::StopMacos));
        for busy in [Now { window: true, ..stop }, Now { apps: 1, ..stop }, Now { busy: true, ..stop }, Now { launching: true, ..stop }, Now { busy: true, ..off }] {
            assert_eq!(run(&mut l, busy, 9), Leave::Stay);
        }
        // Started with Windows: never opened, so macOS isn't shut down.
        assert_eq!(run(&mut Leaving::default(), stop, 9), Leave::Stay);
    }

    #[test]
    fn reads_the_apps_in_macos() {
        assert_eq!(listed("APP|com.a.b|/Applications/A | B.app\r\nzsh: no\nAPP||/x\nAPP|c\n"), [("com.a.b", "/Applications/A | B.app")]);
    }
}
