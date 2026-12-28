//! Installs macOS by itself. Apple has no unattended installation for other PCs, so setup drives macOS
//! Recovery over QMP: it types into Recovery's Terminal and looks at pictures of the screen. The user only
//! sees its progress.
//!
//! The disk to erase is found by what it is, never by a guessed path, and the installer only runs once
//! diskutil says that the volume is mounted and writable.
use crate::graphics::{self, Fault, COMPATIBLE, GPU};
use crate::log::{self, Level};
use crate::password::{self, AutoLogin};
use crate::qmp::Client;
use crate::runtime::{Runtime, VM};
use crate::screens::{self, Found, Picture, Step};
use crate::setup_rules::*;
use crate::{child, host, opencore, paths, qemu, reims, ssh, storage, win};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const DOWNLOAD: u64 = 19_700_000_000;
/// What the macOS disk needs while it installs.
const DISK_PEAK: u64 = 40_000_000_000;
const QMP: Duration = Duration::from_millis(1500);

/// The result of a typed command. Recovery has no network and no shared disk, so the command paints the
/// whole Terminal and setup reads the colour, which works with every font, language and size.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Verdict {
    /// Green.
    Done,
    /// Red.
    Failed,
    /// Magenta: keystrokes were lost, Bash couldn't parse the command and didn't run it.
    Garbled,
}

fn verdict(p: &Picture) -> Option<Verdict> {
    // Relative, so that any Terminal theme works (Tahoe's Recovery paints a muted 108,170,113).
    let red = |[r, g, b]: [i32; 3]| r > 140 && r > g + 50 && r > b + 50;
    let green = p.share(3, |[r, g, b]| g > 120 && g > r + 40 && g > b + 40);
    let magenta = p.share(3, |c @ [r, g, b]| !red(c) && r > 110 && b > 110 && r > g + 40 && b > g + 40);
    let red = p.share(3, red);
    if green > 0.04 && green > red && green > magenta { return Some(Verdict::Done); }
    if red > 0.04 && red > magenta { return Some(Verdict::Failed); }
    (magenta > 0.04).then_some(Verdict::Garbled)
}

/// Typed before every command, as Terminal may have been opened again. Short: each character is a keystroke.
const COLOURS: &str = r#"F(){ printf "\033[$1m\033[2J\033[3J\033[H";i=0;while [ $i -lt 40 ];do printf '%130s\n' '';i=$((i+1));done;printf '\033[0m';};G(){ F 42;};R(){ F 41;};"#;

/// Finds the disk that setup erased: the exact mount point, and writable. From diskutil's data, as its
/// labels differ between versions of macOS.
const FIND_TARGET: &str = r#"V=; for c in '/Volumes/Macintosh HD' /Volumes/MacintoshHD; do I=$(diskutil info -plist "$c" 2>/dev/null) || continue; M=$(printf '%s' "$I" | plutil -extract MountPoint raw -o - - 2>/dev/null); W=$(printf '%s' "$I" | plutil -extract WritableVolume raw -o - - 2>/dev/null); [ "$M" = "$c" ] && [ "$W" = true ] && V=$c; done; [ -n "$V" ]"#;

/// Setup Assistant came back although the offline setup marked it done (Tahoe: the Country, account and
/// FileVault screens at first boot). RWSM's key and sudo already work then: mark it done again, end it and
/// restart the login window, which signs in by itself.
const SKIP_SETUP_ASSISTANT: &str = "D=/private/var/db; S=$D/ConfigurationProfiles/Settings
touch $D/.AppleSetupDone $D/.AppleDiagnosticsSetupDone; chown root:wheel $D/.AppleSetupDone; chmod 644 $D/.AppleSetupDone
rm -f $D/.AppleSetupTermsOfService $D/.AppleSetupResume
mkdir -p $S; touch $S/.cloudConfigProfileInstalled $S/.cloudConfigRecordNotFound
rm -f $S/.cloudConfigHasActivationRecord $S/.cloudConfigRecordFound
defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser rwsm
chmod 644 /Library/Preferences/com.apple.loginwindow.plist
touch /Users/rwsm/.skipbuddy; chown rwsm:staff /Users/rwsm/.skipbuddy
pkill -x 'Setup Assistant'; pkill -x SetupAssistantSpringboard; sleep 2
launchctl kickstart -k system/com.apple.loginwindow 2>/dev/null || pkill -x loginwindow
exit 0
";

/// macOS updates a new account's data at its first sign-in, and that can hang before Finder starts.
const UNSTICK_ACCOUNT_UPDATER: &str = r#"V=$(defaults read /System/Library/CoreServices/SystemVersion ProductVersion 2>/dev/null); B=$(defaults read /System/Library/CoreServices/SystemVersion ProductBuildVersion 2>/dev/null); if [ -n "$V" ] && [ -n "$B" ]; then defaults write com.apple.loginwindow BuildVersionStampAsString -string "$B"; defaults write com.apple.loginwindow SystemVersionStampAsString -string "$V"; defaults write com.apple.loginwindow lastUpdatedBuildVersion -string "$B"; defaults write com.apple.loginwindow lastUpdatedSystemVersion -string "$V"; defaults write com.apple.UserAccountUpdater lastUpdatedBuildVersion -string "$B"; defaults write com.apple.UserAccountUpdater lastUpdatedSystemVersion -string "$V"; fi; sudo -n pkill -TERM -x IndexSettings 2>/dev/null; sudo -n pkill -TERM -x languageassetd 2>/dev/null; sleep 2; sudo -n pkill -9 -x UserAccountUpdater 2>/dev/null; true"#;

const SIGN_IN_STATUS: &str = "sudo -n true && echo console=$(stat -f %Su /dev/console) finder=$(pgrep -x Finder | wc -l | tr -d ' ') sa=$(pgrep -x 'Setup Assistant' | wc -l | tr -d ' ') sb=$(pgrep -x SetupAssistantSpringboard | wc -l | tr -d ' ') uau=$(pgrep -x UserAccountUpdater | wc -l | tr -d ' ')";

struct Snapshot { state: &'static str, percent: f64, title: String, detail: String, error: String }

/// What setup has to do on this PC.
struct Plan { installer: Option<PathBuf>, free: Option<u64>, drive: String }

pub struct Setup {
    root: PathBuf,
    runtime: Arc<Runtime>,
    now: Mutex<Snapshot>,
    running: AtomicBool,
    /// The next try starts Recovery afresh.
    recovery_failed: AtomicBool,
    /// How many times slower commands are typed: raised when one arrived garbled.
    pace: AtomicU32,
    crash_restarts: AtomicU32,
}

/// Setup drives the VM: nothing else may start it.
struct Lock<'a>(&'a Setup);
impl Lock<'_> {
    fn new(setup: &Setup) -> Lock<'_> {
        let _ = fs::write(paths::config(&setup.root, "setup-running"), "setup\n");
        Lock(setup)
    }
}
impl Drop for Lock<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(paths::config(&self.0.root, "setup-running"));
        self.0.running.store(false, Relaxed);
    }
}

fn sleep(ms: u64) { std::thread::sleep(Duration::from_millis(ms)); }

/// Setup's waits are this many times longer where macOS runs emulated.
fn slow() -> u64 { if host::runtime_emulated() { 4 } else { 1 } }

fn gb(bytes: u64) -> f64 { bytes as f64 / 1e9 }

/// RWSM's runtime tools get their files' names in Windows' own code page.
fn usable_path(path: &Path) -> bool { win::decode(&win::ansi(path)) == path.as_os_str() }

fn whole_installer(path: &Path) -> bool { fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 10_000_000_000) }

fn name_of(path: &Path) -> String { path.file_name().unwrap_or_default().to_string_lossy().into() }

impl Setup {
    pub fn new(root: &Path, runtime: Arc<Runtime>) -> Arc<Setup> {
        let ready = paths::config(root, "runtime-ready.json").exists();
        let now = Snapshot {
            state: if ready { "ready" } else { "idle" }, percent: if ready { 100.0 } else { 0.0 },
            title: if ready { "macOS is ready" } else { "" }.into(), detail: String::new(), error: String::new(),
        };
        Arc::new(Setup { root: root.into(), runtime, now: Mutex::new(now), running: false.into(), recovery_failed: false.into(), pace: 1.into(), crash_restarts: 0.into() })
    }

    pub fn busy(&self) -> bool { self.running.load(Relaxed) }

    fn now(&self) -> MutexGuard<'_, Snapshot> { self.now.lock().unwrap_or_else(|e| e.into_inner()) }

    pub fn to_json(&self) -> Value {
        let s = self.now();
        json!({ "state": s.state, "percent": s.percent, "title": s.title, "detail": s.detail, "error": s.error, "busy": self.busy() })
    }

    fn log(&self, line: &str) { log::append_max(&self.root, "provision.log", line, 8 << 20); }

    fn set(&self, state: &'static str, percent: f64, title: &str, detail: &str) {
        let mut s = self.now();
        // The main log gets each new stage once, not every progress update.
        if state != s.state || title != s.title { log::event(&self.root, Level::Info, "setup", &format!("{percent:.0}% {title}")); }
        *s = Snapshot { state, percent, title: title.into(), detail: detail.into(), error: String::new() };
        drop(s);
        self.log(&format!("[{state}] {title}{}{detail}", if detail.is_empty() { "" } else { " — " }));
    }

    fn fail(&self, why: &str) {
        let mut s = self.now();
        (s.state, s.error) = ("failed", why.into());
        log::event(&self.root, Level::Error, "setup", &format!("failed at {:.0}% ({}): {why}", s.percent, s.title));
        drop(s);
        self.log(&format!("[failed] {why}"));
    }

    // ---- what there is to do

    fn plan(&self) -> Plan {
        let made = fs::read_dir(self.root.join("runtime\\reims-ctl\\installers")).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| is_installer(&name_of(p)) && usable_path(p) && whole_installer(p)).last();
        let chosen = || {
            let saved = fs::read(paths::config(&self.root, "installer-path.txt")).ok()?;
            let line = win::decode(saved.split(|&b| b == b'\n').next()?.trim_ascii_end());
            Some(PathBuf::from(line)).filter(|p| is_installer(&name_of(p)) && usable_path(p) && whole_installer(p))
        };
        let folder = storage::location(&self.root);
        Plan { installer: made.or_else(chosen), free: host::disk_space(&folder).map(|(free, _)| free), drive: storage::drive_of(&folder) }
    }

    /// `notice`: what the user has to know about the storage since the start.
    pub fn plan_json(&self, notice: &str) -> Value {
        let p = self.plan();
        let whpx = host::probe_whpx(true);
        let emulated = host::runtime_emulated();
        let problem = if emulated { None } else { host::whpx_unavailable_message(&whpx) };
        let reuse = p.installer.is_some();
        let download = if reuse { 0 } else { DOWNLOAD };
        let kind = storage::drive_kind(&p.drive);
        let mut minutes = if reuse { 45 } else { 75 };
        let mut faster = None;
        if ["hdd", "usb"].contains(&kind) {
            minutes = if reuse { 100 } else { 130 };   // measured: 80 min for the 92 % step alone on USB
            faster = storage::faster_drive(&p.drive, download + DISK_PEAK + 5_000_000_000);
        }
        if emulated { minutes *= 4; }
        let (fast, fast_kind, fast_free) = faster.unwrap_or_default();
        json!({
            "reuse_installer": reuse, "whpx_ready": problem.is_none(), "whpx_problem": problem.unwrap_or_default(), "emulated": emulated,
            "macos_name": p.installer.as_deref().map_or("macOS Tahoe".into(), |i| macos_name(&name_of(i))),
            "download_bytes": download, "disk_needed_bytes": download + DISK_PEAK, "free_bytes": p.free.unwrap_or(0),
            "drive": p.drive, "drive_kind": kind, "fast_drive": fast, "fast_drive_kind": fast_kind, "fast_drive_free": fast_free,
            "storage_path": storage::location(&self.root).to_string_lossy(), "storage_custom": paths::config(&self.root, "storage-path.txt").exists(),
            "storage_notice": notice, "minutes": minutes,
        })
    }

    /// Setup > "Use an installer I already have…".
    pub fn choose_installer(&self, file: &Path) -> Result<(), String> {
        if !is_installer(&name_of(file)) {
            return Err("That isn't a macOS offline installer made by RWSM (its name looks like macOS-Tahoe-26.7.3-25G342-offline-installer.img).".into());
        }
        if !whole_installer(file) { return Err("That installer is incomplete (a whole one is 13-20 GB).".into()); }
        if !usable_path(file) {
            return Err("RWSM can't use a file whose folder names have characters Windows doesn't support for older programs. Move the installer to a folder with a plain name, such as C:\\RWSM-Installers, and choose it there.".into());
        }
        fs::write(paths::config(&self.root, "installer-path.txt"), format!("{}\n", file.display())).map_err(|_| "RWSM couldn't save the installer's location.".into())
    }

    // ---- start

    fn start(self: &Arc<Self>, work: impl FnOnce(&Setup) -> Result<(), String> + Send + 'static) -> Result<(), String> {
        if self.running.swap(true, Relaxed) { return Err("Setup is already running.".into()); }
        let _ = fs::create_dir_all(self.root.join("runtime\\config"));
        *self.now() = Snapshot { state: "idle", percent: 0.0, title: String::new(), detail: String::new(), error: String::new() };
        self.crash_restarts.store(0, Relaxed);
        let setup = self.clone();
        std::thread::spawn(move || {
            win::keep_awake();   // an idle PC would sleep in the middle of the installation
            let lock = Lock::new(&setup);
            if let Err(why) = work(&setup) { return setup.fail(&why); }
            drop(lock);   // no start is allowed while setup holds it
            // finish() shut macOS down: this is its first start without the install window.
            if setup.ready() && setup.runtime.pid() == 0 { let _ = setup.runtime.ensure_running(); }
        });
        Ok(())
    }

    pub fn begin(self: &Arc<Self>, license_accepted: bool) -> Result<(), String> {
        if !license_accepted { return Err("Apple's license must be accepted before macOS can be installed.".into()); }
        self.start(|s| {
            let accepted = json!({
                "license": "Apple macOS Software License Agreement", "accepted": true, "accepted_at": log::timestamp().replace(' ', "T"),
                "accepted_via": "Install in RWSM setup, with the license notice and link shown above it",
            });
            let _ = fs::write(paths::config(&s.root, "license-acceptance.json"), format!("{accepted}\n"));
            s.install()
        })
    }

    /// Only the first boot's part (RWSM's user, key, automatic login, sudo), on an installed macOS that
    /// RWSM can't sign in to.
    pub fn repair(self: &Arc<Self>) -> Result<(), String> {
        if !ssh::tools_available() { return Err(ssh::TOOLS_MISSING.into()); }
        self.start(|s| {
            s.set_up_account()?;
            if !s.ready() { return s.finish(); }
            s.set("ready", 100.0, "macOS is set up for RWSM", "");
            Ok(())
        })
    }

    // ---- the VM

    fn qmp(&self) -> Client { self.runtime.qmp() }
    fn vm_dir(&self) -> &Path { self.runtime.vm_dir() }
    fn up(&self) -> bool { self.qmp().status(QMP).is_some() }
    fn ready(&self) -> bool { paths::config(&self.root, "runtime-ready.json").exists() }
    /// It has macOS 27, which has no compatible graphics.
    fn has_27(&self) -> bool { self.vm_dir().join(opencore::RECOVERY).exists() }
    fn installing_mark(&self) -> PathBuf { self.vm_dir().join("rwsm-installing") }
    fn disk_size(&self) -> u64 { fs::metadata(self.vm_dir().join("disk.qcow2")).map_or(0, |m| m.len()) }

    fn reims(&self, args: &[&str]) -> Result<String, String> {
        let starting = args[0] == "start";
        if starting {
            // Another program on the SSH port made QEMU's forward fail, and setup then waited 20 minutes
            // at 96 % for a sign-in that could never connect.
            let port = ssh::port(&self.root);
            if !self.up() && !ssh::port_free(port) {
                if let Some(next) = ssh::free_port(port).filter(|&p| p != port) {
                    if self.reims(&["set", VM, "--ssh-port", &next.to_string()]).is_ok() { self.log(&format!("SSH port {port} is used by another program; using {next}")); }
                }
            }
            log::keep_previous_run(&self.root, self.vm_dir());
        }
        let mut out = Vec::new();
        let code = child::stream(&mut reims::command(&self.root, args), Duration::MAX, &mut |chunk| {
            out.extend_from_slice(chunk);
            // The percentages are those of each step of the download, so they go back to zero.
            let Some(end) = out.iter().rposition(|&b| b == b'%') else { return };
            let begin = out[..end].iter().rposition(|b| !b.is_ascii_digit() && *b != b'.').map_or(0, |i| i + 1);
            let percent = String::from_utf8_lossy(&out[begin..end]);
            let mut s = self.now();
            if s.state == "downloading" && percent.parse().is_ok_and(|p: f64| p <= 100.0) {
                s.detail = format!("Current download step: {percent}% (the download has several steps)");
            }
        }).unwrap_or(-1);
        let out = String::from_utf8_lossy(&out).into_owned();
        let args = args.join(" ");
        self.log(&format!("reims-ctl {args} -> {code}\n{}", &out[out.ceil_char_boundary(out.len().saturating_sub(4000))..]));
        if code == 0 { return Ok(out); }
        log::command_failure(&self.root, "setup", &args, code, &out);
        // A GPU below reims-vgpu's floor (Intel Iris Xe lacks shaderInt64) makes QEMU exit at once.
        if starting && graphics::fault_in_log(&(out.clone() + &self.runtime.qemu_log(64 << 10))) == Some(Fault::BelowFloor) && self.use_compatible(Fault::BelowFloor) {
            return self.reims(&["start", VM]);
        }
        Err(out)
    }

    /// VMware SVGA draws on every PC. Settings > Graphics says why it is on and can switch back.
    fn use_compatible(&self, fault: Fault) -> bool {
        if self.runtime.graphics() != GPU || self.has_27() || self.reims(&["set", VM, "--graphics", COMPATIBLE]).is_err() { return false; }
        self.log(&format!("{}: continuing with compatible graphics (VMware SVGA)", fault.name()));
        self.runtime.record_fallback(fault);
        true
    }

    /// Ends QEMU through its own commands: killed, it loses the index entries of the disk's image that it
    /// still holds, and with them what macOS just wrote.
    fn quit_qemu(&self) {
        for command in [r#"{"execute":"stop"}"#, r#"{"execute":"quit"}"#] { let _ = self.qmp().execute(command, Duration::from_secs(30)); }
        for _ in 0..60 { if self.runtime.pid() == 0 { return; } sleep(1000); }
    }

    /// Off, really gone (it holds the SSH port and the disk for a moment longer) and on again.
    fn restart_vm(&self) -> bool {
        let _ = self.reims(&["stop", VM, "--force"]);
        for _ in 0..30 { if !self.up() { break; } sleep(1000); }
        sleep(3000);
        for _ in 0..4 {
            if self.reims(&["start", VM]).is_ok() { return true; }
            self.log("start failed, retrying");
            let _ = self.reims(&["stop", VM, "--force"]);
            sleep(5000);
        }
        false
    }

    /// Restarts a VM that stopped by itself. True: it had.
    fn recover_stopped(&self) -> Result<bool, String> {
        let Some(state) = self.qmp().status(QMP).filter(|s| ["paused", "internal-error", "io-error", "guest-panicked"].contains(&s.as_str())) else { return Ok(false) };
        if state == "io-error" {
            self.check_space(4_000_000_000)?;   // nearly always a full drive
            return Err("The macOS disk reported an I/O error. Check free space and save a diagnostic report before retrying.".into());
        }
        let attempt = self.crash_restarts.fetch_add(1, Relaxed) + 1;
        if attempt > 6 { return Err("The macOS runtime repeatedly stopped during setup. Your installer and disk are preserved; save a diagnostic report.".into()); }
        self.log(&format!("setup runtime stopped ({state}); restarting the existing disk, attempt {attempt}"));
        self.reims(&["stop", VM, "--force"]).and_then(|_| self.reims(&["start", VM]))
            .map_err(|_| "RWSM couldn't restart the stopped macOS runtime. Your installer and disk are preserved.")?;
        Ok(true)
    }

    /// QEMU pauses the disk on a full drive, and setup then stayed at its percentage without a word.
    fn check_space(&self, needed: u64) -> Result<(), String> {
        let folder = if self.vm_dir().exists() { self.vm_dir().into() } else { storage::location(&self.root) };
        let Some((free, _)) = host::disk_space(&folder).filter(|(free, _)| *free < needed) else { return Ok(()) };
        Err(format!("The drive {} is almost full ({:.1} GB free). Free at least {:.0} GB, then open RWSM to continue setup. Everything downloaded so far is kept.",
            storage::drive_of(&storage::location(&self.root)), gb(free), gb(needed)))
    }

    // ---- its screen and keyboard

    fn picture_file(&self) -> PathBuf { self.root.join("cache\\tmp\\prov_screen.ppm") }

    fn screen(&self) -> Option<Picture> {
        let file = self.picture_file();
        let _ = fs::create_dir_all(file.parent()?);
        self.qmp().screendump(&file).ok()?;
        Picture::from_ppm(&fs::read(file).ok()?)
    }

    /// Keeps the last picture for the diagnostic report.
    fn keep_picture(&self, name: &str) {
        let _ = fs::create_dir_all(self.root.join("logs"));
        let _ = fs::copy(self.picture_file(), self.root.join("logs").join(name));
    }

    /// The same setup screen in two pictures.
    fn setup_screen(&self, first: Option<Found>) -> Option<Step> {
        let first = first?;
        sleep(2000);
        (screens::recognize(&self.screen()?)?.step == first.step).then_some(first.step)
    }

    /// Clears the Terminal, waits until no old colour is on the screen, and types a command that paints
    /// its result. False when it couldn't be typed.
    fn type_command(&self, command: &str, failure_log: Option<&str>) -> bool {
        // Bash parses the whole line before it runs any of it, so RWSM_RAN is only set when enough of it
        // arrived. The check after it waits in Terminal's input until the command ends, which is why the
        // command reads /dev/null.
        let failure = failure_log.map_or("R".into(), |log| format!("{{ R; printf '\\033[H'; tail -n 20 '{log}'; }}"));
        let line = format!("{COLOURS} printf '\\033[0m'; printf '\\033[2J\\033[3J\\033[H'; RWSM_RAN=1 &&\n( {command}\n) </dev/null && G || {failure}\n[ -n \"$RWSM_RAN\" ] || F 45\n");
        self.log(&format!("guest$ {command}"));
        let pace = Duration::from_millis(12 * self.pace.load(Relaxed) as u64);
        // The empty line also takes a keystroke lost while Terminal's window comes up.
        if !self.qmp().type_text(&format!("\nunset RWSM_RAN; {COLOURS} printf '\\033[0m\\033[2J\\033[3J\\033[H'\n"), pace, pace) {
            self.log("failed to send Recovery Terminal reset command");
            return false;
        }
        for _ in 0..60 {
            if self.screen().is_some_and(|p| verdict(&p).is_none()) { break; }
            sleep(1000);
        }
        let sent = self.qmp().type_text(&line, pace, pace);
        if !sent { self.log("failed to send Recovery Terminal command"); }
        sent
    }

    /// The colour of the last command; None after `seconds` without one.
    fn wait_verdict(&self, seconds: u64, tick: &dyn Fn(u64)) -> Option<Verdict> {
        let mut woken = None;
        for t in (0..seconds).step_by(3) {
            if let Some(p) = self.screen() {
                if let Some(v) = verdict(&p) { return Some(v); }
                // Recovery turns its display off after ~10 minutes, which hides the result of a long command.
                if p.share(8, |c| c.iter().any(|&v| v > 16)) <= 0.05 && woken.is_none_or(|w| t - w >= 30) {
                    woken = Some(t);
                    self.qmp().wake();
                    sleep(1500);
                    continue;
                }
            }
            tick(t);
            sleep(3000);
        }
        None
    }

    fn slow_down(&self, attempt: u32) {
        let pace = if attempt == 0 { 3 } else { 6 };
        self.pace.store(pace, Relaxed);
        self.log(&format!("it arrived garbled; typing {pace}x slower and sending it again"));
    }

    /// Runs a command in Recovery's Terminal, again and slower when it arrived garbled. None: it couldn't be typed.
    fn run(&self, step: &str, command: &str, failure_log: Option<&str>, seconds: u64, tick: &dyn Fn(u64)) -> Option<bool> {
        for attempt in 0.. {
            if !self.type_command(command, failure_log) { return None; }
            let result = self.wait_verdict(seconds, tick);
            self.log(&format!("{step} verdict: {}", match result {
                Some(Verdict::Done) => "success",
                Some(Verdict::Failed) => "command failed",
                Some(Verdict::Garbled) => "typed command arrived garbled",
                None => "no verdict before timeout",
            }));
            if result != Some(Verdict::Done) { self.keep_picture("installer-error-screen.ppm"); }
            if result != Some(Verdict::Garbled) || attempt == 2 { return Some(result == Some(Verdict::Done)); }
            self.slow_down(attempt);
            sleep(2000);
        }
        unreachable!()
    }

    /// Terminal's window: its slate background (about 38,44,56) over a real part of the screen. Recovery
    /// and Apple's setup screens don't use that colour, so nothing is typed into their windows.
    fn terminal_visible(&self) -> bool {
        self.screen().is_some_and(|p| p.share(5, |[r, g, b]| (r - 38).abs() <= 9 && (g - 44).abs() <= 9 && (b - 56).abs() <= 9 && b >= r + 10) > 0.05)
    }

    /// Terminal's shortcut, the same at any resolution.
    fn terminal_shortcut(&self) {
        self.qmp().key("esc");
        sleep(800);
        if !self.qmp().combo(&["shift", "meta_l", "t"], Duration::from_millis(100)) { self.log("couldn't send Recovery Terminal shortcut"); }
        sleep(6000);
    }

    /// A fresh Recovery can ask for its language first and has no menu bar until then. Keeps
    /// English, the selected row; Return is the second try, as it didn't close the picker on one PC.
    /// True when the picker was there and is gone.
    fn pass_language_picker(&self) -> bool {
        let find = || self.screen().map(|p| screens::language_picker(&p));
        if find().flatten().is_none() { return false; }
        for attempt in 0..4 {
            sleep(1000);   // still there a moment later: it has finished drawing
            if let Some((x, y)) = find().flatten() {
                self.log("Recovery asks for its language: continuing in English");
                if !(if attempt % 2 == 1 { self.qmp().key("ret") } else { self.qmp().click(x, y) }) { self.log("couldn't answer Recovery's language picker"); }
            }
            for _ in 0..10 {
                sleep(1000);
                if find() == Some(None) {
                    sleep(10_000);   // Recovery's own window and menu bar come up
                    return true;
                }
            }
        }
        self.log("Recovery's language picker is still on screen");
        false
    }

    /// Terminal in the installer's Recovery, checked twice: its window is on the screen before anything is
    /// typed, then a command paints green.
    fn open_terminal(&self) -> bool {
        let q = self.qmp();
        for attempt in 0..5 {
            q.key("shift");   // Recovery turns its screen off after minutes, and the first key only wakes it
            sleep(1500);
            self.pass_language_picker();
            // A picker that looks different isn't recognised: take its selected language.
            if attempt == 1 {
                self.log("no Terminal yet; pressing Return in case Recovery is asking for a language");
                q.key("ret");
                sleep(15_000);
            }
            self.terminal_shortcut();
            if !self.terminal_visible() {   // Utilities > Terminal; places are shares of the screen
                q.click(122 * 32767 / 872, 7 * 32767 / 492);
                sleep(1200);
                q.click(125 * 32767 / 872, 48 * 32767 / 492);
                sleep(5000);
            }
            if self.terminal_visible() {
                // An interrupted command may have left Bash waiting for the rest of a line.
                q.combo(&["ctrl", "c"], Duration::from_millis(100));
                sleep(3000);
                if self.type_command("true", None) && self.wait_verdict(30, &|_| {}) == Some(Verdict::Done) { return true; }
            }
            self.log("Terminal not confirmed, retrying");
            q.key("esc");
            sleep(5000);
        }
        false
    }

    // ---- installing macOS

    /// A VM without its vm.toml (its folder was deleted, or the PC stopped while it was made) blocks
    /// `create` for good. Clears what blocks and keeps the files; false when it isn't this installation's.
    fn clear_broken(&self, out: &str) -> bool {
        let listed = out.contains(&format!("a VM named {VM} already exists"));
        if !listed && !out.contains("is not empty: choose a new or empty directory") { return false; }
        if listed {
            let Some(config) = std::env::var_os("REIMS_CTL_CONFIG_DIR") else { return false };
            if !reims::is_stale(&Path::new(&config).join("vms.toml"), VM, self.vm_dir()) { return false; }
        }
        if self.up() { return false; }
        let Ok(kept) = reims::set_aside(self.vm_dir()) else { return false };
        if let Some(kept) = kept { self.log(&format!("the runtime's settings (vm.toml) are gone; its other files are kept in {}", kept.display())); }
        if listed && self.reims(&["delete", VM, "--yes", "--keep-files"]).is_err() { return false; }
        self.log("cleared a broken runtime entry; creating the runtime again");
        true
    }

    fn create(&self) -> Result<(), String> {
        if self.runtime.installed() { self.log("reusing existing runtime definition"); return Ok(()); }
        let installer = self.plan().installer;
        match installer {
            Some(_) => self.set("creating", 2.0, "Preparing macOS", "Using the installer already on this PC"),
            None => self.set("downloading", 2.0, "Downloading macOS from Apple", "About 19.7 GB"),
        }
        let host_mib = host::memory().0 >> 20;
        // More while it installs, on PCs that have plenty.
        let memory = format!("{}M", if host_mib >= 24 * 1024 { 8192 } else { memory_mib(if host_mib == 0 { 16384 } else { host_mib }, "") });
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let cpus = if threads >= 16 { "8" } else if threads >= 12 { "6" } else { "4" };
        let port = ssh::free_port(2222).unwrap_or(2222).to_string();
        // The installer that is there, by name: a newer one at Apple must not start another download.
        let file = installer.map(|i| i.to_string_lossy().into_owned());
        let source: &[&str] = match &file { Some(file) => &["--installer", file], None => &["--macos", "tahoe", "--offline"] };
        // Silent and without a network until the account exists: Setup Assistant can speak its questions.
        let args = [&["create", VM], source, &["--memory", &memory, "--cpus", cpus, "--ssh-port", &port, "--network", "false", "--audio", "false"]].concat();
        let made = self.reims(&args).or_else(|out| if self.clear_broken(&out) { self.reims(&args) } else { Err(out) });
        if let Err(out) = made {
            return Err(if out.contains(&format!("a VM named {VM} already exists")) {
                "A RWSM runtime with this name is already registered elsewhere. Save a diagnostic report so the existing runtime can be located safely."
            } else { create_failure(&out) }.into());
        }
        let _ = self.reims(&["set", VM, "--env", "REIMS_VGPU_WINDOW=1"]);
        if graphics::below_floor(host::probe_gpu().vulkan) { self.use_compatible(Fault::BelowFloor); }
        self.set_install_options();
        Ok(())
    }

    /// While macOS installs: the disk image's index in memory, and no flush to the disk for each one the
    /// installer asks for (minutes of the 92 % step on SSDs, far more on hard disks). After a crash setup
    /// runs again anyway. The first boot replaces these options.
    fn set_install_options(&self) {
        if self.ready() || self.up() { return; }
        let toml = self.runtime.toml();
        let Some(args) = qemu::setup_args(&toml, self.vm_dir()) else { return };
        // One made by an older version and started since the update has no QMP socket of RWSM's: setup
        // took it for stopped and started it for ever.
        if !qemu::has_main_socket(&toml, self.vm_dir()) && self.runtime.pid() != 0 {
            self.log("the runtime is running without RWSM's QMP socket (made by an older RWSM); restarting it");
            if self.reims(&["stop", VM]).is_err() { let _ = self.reims(&["stop", VM, "--force"]); }
        }
        let _ = self.reims(&["set", VM, "--extra-args", &args]);
    }

    /// Whether an installed macOS came up instead of the installer: its account answers, or its Setup
    /// Assistant is on the screen (Esc there would open the VoiceOver tutorial).
    fn macos_came_up(&self) -> bool {
        let found = self.reachable(8000) || self.setup_screen(self.screen().and_then(|p| screens::recognize(&p))).is_some();
        if found {
            self.log("booting recovery: an installed macOS came up; preserving disk and continuing its setup");
            let _ = fs::remove_file(self.installing_mark());
        }
        found
    }

    /// Starts the installer's Recovery with a Terminal. False: macOS is already installed.
    fn boot_installer(&self) -> Result<bool, String> {
        self.set("booting", 42.0, "Starting the macOS installer", "");
        // After Recovery failed, a fresh start: the same one still shows the screen that setup couldn't get
        // past, or has lost the disks startosinstall unmounted. It stayed up for the report.
        if self.recovery_failed.swap(false, Relaxed) && self.up() {
            self.log("retry: restarting the macOS installer from a clean start");
            self.quit_qemu();
            if self.runtime.pid() != 0 { let _ = self.reims(&["stop", VM, "--force"]); }
        }
        self.set_install_options();
        if !self.up() { self.reims(&["start", VM]).map_err(|out| start_failure(&out, "The macOS installer didn't start."))?; }
        let limit = 600 * slow();
        let mut drawn = false;
        for t in (0..limit).step_by(5) {
            if self.recover_stopped()? { sleep(5000); continue; }
            if t > 0 && t % 15 == 0 && self.reachable(5000) { drawn = true; break; }
            // An untouched Recovery turns its screen off, which looked like "still booting".
            if t >= 60 && t % 30 == 0 { self.qmp().key("shift"); sleep(1500); }
            if self.screen().is_some_and(|p| p.lit() > 0.02) { sleep(15_000); drawn = true; break; }
            sleep(5000);
        }
        if !drawn { return Err(format!("The macOS installer didn't finish starting within {} minutes.", limit / 60)); }
        if self.macos_came_up() { return Ok(false); }
        if self.open_terminal() { return Ok(true); }
        if self.macos_came_up() { return Ok(false); }   // it can finish booting meanwhile
        self.recovery_failed.store(true, Relaxed);
        Err("RWSM couldn't take control of the macOS installer.".into())
    }

    fn start_installer(&self) -> Result<(), String> {
        let slow = slow();
        self.set("disk", 46.0, "Preparing the disk", "");
        // The internal disk that holds neither OpenCore nor the installer. One that already has "Macintosh
        // HD" (an interrupted run) is kept.
        let prepare = format!("if ( {FIND_TARGET} ); then true; elif [ -e '/Volumes/Macintosh HD' ] || [ -e /Volumes/MacintoshHD ]; then false; else T=; for d in $(diskutil list internal physical | grep '^/dev/disk' | cut -d' ' -f1); do diskutil list $d | grep -qE 'OPENCORE|Installer|RECOVERY' || T=$d; done; [ -n \"$T\" ] && diskutil eraseDisk APFS 'Macintosh HD' GPT $T; fi");
        if !self.run("disk preparation", &prepare, None, 180 * slow, &|_| {}).ok_or("RWSM couldn't send the disk preparation command. Save a diagnostic report.")? {
            return Err("The disk for macOS couldn't be prepared.".into());
        }
        // A mounted, writable volume, never a folder of that name on Recovery's read-only disk.
        if !self.run("disk selection", FIND_TARGET, None, 60 * slow, &|_| {}).ok_or("RWSM couldn't check the prepared disk. Save a diagnostic report.")? {
            return Err("The prepared disk wasn't available to the installer.".into());
        }

        self.set("copying", 50.0, "Copying the installer", "This takes a few minutes");
        let script = fs::read_to_string(self.root.join("src\\rwsm-guest\\provision\\rwsm-stage-installer.sh")).unwrap_or_default().replace('\r', "");
        if script.is_empty() { return Err("The installer preparation script is missing. Repair the RWSM installation.".into()); }
        let copy = format!("(\n{FIND_TARGET} &&\n{} &&\nsh /tmp/rwsm-stage-installer.sh \"$V\"\n) > /tmp/rwsm-copy.log 2>&1", transfer(&script, "/tmp/rwsm-stage-installer.sh"));
        let progress = |t: u64| {
            let mut s = self.now();
            s.percent = 50.0 + (t as f64 / 60.0).min(7.0);
            s.detail = format!("Preparing the local installer; {} min elapsed. Your downloaded installer is kept.", t / 60);
        };
        if !self.run("installer copy", &copy, Some("/tmp/rwsm-copy.log"), 7200 * slow, &progress).ok_or("RWSM couldn't send the installer copy command. Save a diagnostic report.")? {
            return Err("The macOS installer couldn't be copied to the disk.".into());
        }

        // The user accepted Apple's license in setup (license-acceptance.json) before begin() did anything.
        self.set("installing", 58.0, "Installing macOS", "Your PC can be used normally meanwhile");
        // The script names the app it checked, on the target or on the installer's own disk. startosinstall
        // restarts the VM when it succeeds; if it refuses the app on the installer's disk, copy that first.
        let install = format!("{FIND_TARGET} && {}", r#"A=$(cat /tmp/rwsm-installer-app 2>/dev/null); [ -x "$A/Contents/Resources/startosinstall" ] || A=$(ls -d "$V"/Applications/Install\ macOS*.app | head -1); [ -n "$A" ] && { "$A/Contents/Resources/startosinstall" --agreetolicense --volume "$V" || { case "$A" in "$V"/*) false;; esac && echo 'No-copy installer refused; copying it' && RWSM_STAGE_COPY=1 sh /tmp/rwsm-stage-installer.sh "$V" && A=$(cat /tmp/rwsm-installer-app) && "$A/Contents/Resources/startosinstall" --agreetolicense --volume "$V"; }; } > /tmp/rwsm-install.log 2>&1"#);
        for attempt in 0.. {
            if !self.type_command(&install, Some("/tmp/rwsm-install.log")) { return Err("RWSM couldn't start the macOS installation command. Save a diagnostic report.".into()); }
            // A result only comes from a line that arrived garbled, and at once.
            let garbled = (0..10).any(|_| { sleep(2000); self.screen().is_some_and(|p| verdict(&p) == Some(Verdict::Garbled)) });
            if !garbled { break; }
            if attempt == 2 { return Err("RWSM's typing into the macOS installer kept arriving garbled. Save a diagnostic report.".into()); }
            self.slow_down(attempt);
        }
        let _ = fs::write(self.installing_mark(), "startosinstall launched\n");
        Ok(())
    }

    /// startosinstall prepares, then restarts into the installer, which restarts several more times. Done
    /// is only a recognised first screen of the new macOS: a file's size and a lit screen prove nothing.
    /// False: the VM is back in Recovery, where nothing installs any more.
    fn wait_installed(&self) -> Result<bool, String> {
        let slow = slow();
        let done = |why: &str| { self.log(why); let _ = fs::remove_file(self.installing_mark()); };
        // At most the ~20 GB after the copy: a resumed installation may already have most of macOS.
        let start = self.disk_size().min(20 << 30);
        // With macOS fully written, a black first boot needs no long wait to be told from an installation.
        let dark_limit = if self.disk_size() >= INSTALLED { 10 * 60 } else { 45 * 60 } * slow;
        let began = Instant::now();
        let (mut last_size, mut quiet_since, mut card_since, mut woken) = (self.disk_size(), None, None, None::<u64>);
        let (mut saw_dark, mut traced, mut minute) = (false, None, None);
        let (mut dark, mut recovery) = (Stuck::default(), Stuck::default());
        let mut t = 0;
        while t < 4 * 3600 * slow {
            if minute.is_some() { sleep(if t < 180 { 5000 } else { 10_000 }); }
            t = began.elapsed().as_secs();
            if minute != Some(t / 60) {
                minute = Some(t / 60);
                self.now().detail = format!("macOS is installing and may restart several times. Waiting for initial setup; {} min elapsed.", t / 60);
            }
            if !self.up() {   // macOS powered off instead of restarting
                self.log("runtime stopped during install; starting it again");
                let _ = self.reims(&["start", VM]);
                continue;
            }
            if self.recover_stopped()? { continue; }
            self.check_space(2_000_000_000)?;
            let size = self.disk_size();
            if let Some(p) = self.screen() {
                let found = screens::recognize(&p);
                if size != last_size { (last_size, quiet_since) = (size, None); } else if quiet_since.is_none() { quiet_since = Some(t); }
                let lit = p.share(97, |[r, g, b]| r + g + b > 60);
                let is_dark = lit < 0.05;   // a boot or installation screen
                saw_dark |= is_dark;
                // On some AMD PCs the installed macOS runs with a black screen for hours, and only
                // Recovery's screen works: go on with the account there. SSH proves the result.
                if dark.seconds(is_dark, t, size).is_some_and(|s| s >= dark_limit) && size >= INSTALLED {
                    done(&format!("first boot shows no picture for {} min with macOS written ({:.0} GB); continuing with account setup from Recovery", dark_limit / 60, gb(size)));
                    return Ok(true);
                }
                // startosinstall runs in Terminal, which hides Recovery's window: seeing it means that
                // nothing installs. Setup waited there for up to 4 hours.
                let in_recovery = screens::recovery_window_visible(&p) || screens::language_picker(&p).is_some();
                if recovery.seconds(in_recovery, t, size).is_some_and(|s| s >= 120 * slow) {
                    done("the installation stopped: macOS restarted into Recovery");
                    return Ok(false);
                }
                let quiet_for = quiet_since.map_or(0, |q| t - q);
                if traced != Some(t / 300) {   // tells a slow installation from one that stopped
                    traced = Some(t / 300);
                    self.log(&format!("install trace: {} min, disk {:.1} GB, unchanged {} min, screen {:.0}% lit, {}", t / 60, gb(size), quiet_for / 60, lit * 100.0,
                        if found.is_some() { "setup screen" } else if saw_dark { "restarted" } else { "no restart yet" }));
                }
                if found.is_none() && screens::card_visible(&p) {
                    let since = *card_since.get_or_insert(t);
                    if saw_dark && t >= 8 * 60 * slow && t - since >= 90 * slow && quiet_for >= 120 * slow {
                        done("macOS initial setup detected (unrecognised Setup Assistant screen, disk quiet); starting RWSM account setup");
                        return Ok(true);
                    }
                } else { card_since = None; }
                // Before the colours: the Country and Welcome screens can have enough red to look like a failure.
                if found.is_some() && self.setup_screen(found).is_some() {
                    done("macOS initial setup detected; starting RWSM account setup");
                    return Ok(true);
                }
                match verdict(&p) {
                    None => self.keep_picture("last-installer-screen.ppm"),
                    Some(Verdict::Failed) => {
                        let _ = fs::remove_file(self.installing_mark());
                        self.keep_picture("installer-error-screen.ppm");
                        self.recovery_failed.store(true, Relaxed);
                        return Err("The macOS installer reported an error before first boot. Save a diagnostic report.".into());
                    }
                    _ => {}
                }
                if p.lit() <= 0.05 && woken.is_none_or(|w| t - w >= 60) {
                    woken = Some(t);
                    self.qmp().wake();
                }
            }
            // From startosinstall to the first boot the disk grows ~38 GB (measured on Tahoe).
            let grown = size.saturating_sub(start) as f64 / (36u64 << 30) as f64;
            let mut s = self.now();
            s.percent = s.percent.max((58.0 + grown * 34.0).min(92.0));
        }
        Err(format!("Installing macOS took longer than {} hours and was stopped.{}", 4 * slow, nested_note()))
    }

    // ---- the account
    //
    // The new macOS would stop at Setup Assistant without an account RWSM can use. The account is made from
    // the installed disk's own Recovery, which needs no installer: a folder on Windows shows up as a USB
    // stick, OpenCore's boot menu starts Recovery, and a script on the stick does the rest.

    /// Runs a command in macOS as RWSM's user.
    fn guest(&self, command: &str, timeout_ms: u64) -> Option<(i32, String)> {
        let mut c = ssh::command(&self.root, "ssh", 8)?;
        child::output(c.args([ssh::HOST, command]), Duration::from_millis(timeout_ms))
    }

    /// RWSM's account, key and sudo work.
    fn reachable(&self, timeout_ms: u64) -> bool { self.guest("sudo -n true", timeout_ms).is_some_and(|(code, _)| code == 0) }

    /// And its desktop is up. sshd answers before anyone is signed in.
    fn signed_in(&self, timeout_ms: u64) -> bool {
        self.guest("sudo -n true && [ \"$(stat -f %Su /dev/console)\" = rwsm ] && pgrep -x Finder >/dev/null && ! pgrep -x 'Setup Assistant' >/dev/null && ! pgrep -x SetupAssistantSpringboard >/dev/null", timeout_ms)
            .is_some_and(|(code, _)| code == 0)
    }

    fn restart_macos(&self) {
        // The connection can end before the answer.
        if self.guest("sudo -n /sbin/shutdown -r now", 15_000).is_none_or(|(code, _)| code != 0) { self.log("restart request ended without an answer; waiting for the desktop"); }
        sleep(10_000);
    }

    /// The files for the stick. It holds the password in clear text: the caller deletes it.
    fn make_payload(&self, folder: &Path) -> Result<(), String> {
        if !ssh::tools_available() { return Err(ssh::TOOLS_MISSING.into()); }
        let guest = self.root.join("runtime\\config\\guest");
        let _ = fs::create_dir_all(&guest);
        let (key, public) = (guest.join("id_ed25519"), guest.join("id_ed25519.pub"));
        if !key.exists() {   // made once, on this PC, never shipped
            let made = ssh::tool("ssh-keygen").and_then(|tool| child::status(std::process::Command::new(tool).args(["-q", "-t", "ed25519", "-N", "", "-C", "rwsm-runtime", "-f"]).arg(&key), Duration::from_secs(60)));
            if made != Some(0) || !public.exists() { return Err("Windows' OpenSSH client (ssh-keygen) isn't available.".into()); }
        }
        ssh::private_key(&self.root).ok_or("RWSM couldn't protect its private SSH key.")?;   // OpenSSH refuses one others can read
        // Only for automatic login: RWSM itself signs in with the key.
        let file = guest.join("password");
        let mut password = fs::read_to_string(&file).unwrap_or_default().trim_end_matches(['\n', '\r', ' ']).to_string();
        if password.is_empty() {
            password = win::random_text("ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789", 20);
            fs::write(&file, &password).map_err(|_| "RWSM couldn't save its macOS password.")?;
        }
        let _ = fs::remove_dir_all(folder);
        let script = "rwsm-offline-setup.sh";
        fs::create_dir_all(folder)
            .and_then(|_| fs::copy(public, folder.join("authorized_keys")))
            .and_then(|_| fs::write(folder.join("password"), &password))
            .and_then(|_| fs::write(folder.join("kcpassword"), password::kc_password(&password)))
            .and_then(|_| fs::copy(self.root.join("src\\rwsm-guest\\provision").join(script), folder.join(script)))
            .map(drop).map_err(|_| "RWSM's setup files are missing. Reinstall RWSM.".into())
    }

    /// The installed macOS is selected in OpenCore's menu, and its Recovery comes next. Any key stops the
    /// menu's countdown of 5 seconds.
    fn pick_recovery(&self) -> bool {
        let q = self.qmp();
        let selection = || self.screen().and_then(|p| screens::boot_menu_selection(&p));
        let Some(from) = (0..300 * slow()).find_map(|_| { sleep(200); selection() }) else { self.log("the boot menu didn't show"); return false };
        q.key("right");
        for _ in 0..10 {
            sleep(200);
            if selection().is_some_and(|x| x > from) { self.log("picked Recovery in the boot menu"); return q.key("ret"); }
        }
        self.log("the boot menu's selection didn't move");
        false
    }

    /// A number for what is on the screen: 0 when that isn't a user interface yet (nearly black, or a plain
    /// screen such as the firmware's). Recovery has a gradient, a window and icons.
    fn look(&self) -> Option<u64> {
        let p = self.screen()?;
        let (mut look, mut lit, mut n) = (1469598103934665603u64, 0, 0);
        let mut colours = std::collections::HashSet::new();
        for y in (0..p.h).step_by(8) {
            for x in (0..p.w).step_by(8) {
                let [r, g, b] = p.at(x, y);
                look = (look ^ (r >> 3 | (g >> 3) << 5 | (b >> 3) << 10) as u64).wrapping_mul(1099511628211);
                n += 1;
                lit += (r + g + b > 60) as u32;
                colours.insert((r >> 4, g >> 4, b >> 4));
            }
        }
        Some(if lit * 20 > n && colours.len() >= 24 { look } else { 0 })
    }

    /// Starts the installed disk's Recovery and opens Terminal, with OpenCore's menu or Cmd+R.
    fn boot_recovery(&self, boot_menu: bool) -> bool {
        let q = self.qmp();
        for attempt in 1..=4 {
            if !self.restart_vm() { return false; }
            for _ in 0..50 { if q.status(Duration::from_millis(500)).is_some() { break; } sleep(200); }
            if boot_menu {
                if !self.pick_recovery() { continue; }
            } else {
                // Tapped through OpenCore's start, as it forgets keys that don't repeat. It looks only once,
                // right after it starts: this misses about half the time.
                let began = Instant::now();
                while began.elapsed() < Duration::from_secs(25) {
                    q.keys(&[("meta_l", true), ("r", true)]);
                    sleep(40);
                    q.keys(&[("r", false)]);
                    sleep(40);
                }
                q.keys(&[("meta_l", false)]);
            }
            // Recovery takes 60-100 s. Wait until the screen has something on it and stays the same (the boot
            // progress bar moves). Nothing but the shortcut is sent until Terminal is seen: Return in
            // Recovery's window would start restoring.
            let (mut before, mut settled, mut opened) = (0, 0, false);
            for t in (0..300 * slow()).step_by(5) {
                sleep(5000);
                let look = self.look();
                settled = if look.is_some_and(|l| l != 0 && l == before) { settled + 1 } else { 0 };
                before = look.unwrap_or(0);
                self.log(&format!("recovery wait {t} s: {}, still {settled}", match look { None => "no screen", Some(0) => "not a UI yet", _ => "UI" }));
                if settled < 3 { continue; }
                // Missed, and macOS itself started: Esc would open its VoiceOver tutorial. Start over at once.
                if self.screen().is_some_and(|p| screens::recognize(&p).is_some()) { self.log("macOS started instead of Recovery"); break; }
                (settled, before) = (0, 0);
                if self.pass_language_picker() { continue; }
                opened = (0..3).any(|_| {
                    self.terminal_shortcut();
                    let after = self.look().unwrap_or(0);
                    let seen = self.terminal_visible();
                    self.log(&format!("terminal shortcut: screen {}, terminal {}", if Some(after) != look { "changed" } else { "unchanged" }, if seen { "seen" } else { "not seen" }));
                    after != 0 && Some(after) != look && seen
                });
                if opened { break; }
            }
            if opened {
                sleep(3000);
                // Only Recovery has the stick and a root Terminal, so this can't succeed by accident.
                if self.type_command("ls /Volumes/*/rwsm-offline-setup.sh >/dev/null", None) && self.wait_verdict(60, &|_| {}) == Some(Verdict::Done) { return true; }
            }
            self.log(&format!("Recovery Terminal not confirmed (attempt {attempt})"));
        }
        false
    }

    fn set_up_account(&self) -> Result<(), String> {
        self.set("first_boot", 93.0, "Setting up macOS for RWSM", "Creating the runtime's account");
        if self.signed_in(30_000) { self.log("first-boot setup: already reachable"); return Ok(()); }
        if self.reachable(10_000) {
            self.log("first-boot setup: account and key already work; resuming desktop setup without Recovery");
            return self.wait_signed_in();
        }
        let folder = self.root.join("cache\\tmp\\rwsm-payload");
        let done = self.make_payload(&folder).and_then(|_| self.make_account(&folder));
        let _ = fs::remove_dir_all(&folder);
        done?;

        self.set("first_boot", 96.0, "Starting macOS", "First sign-in");
        self.reims(&["set", VM, "--network", "true"]).map_err(|_| "RWSM couldn't enable the macOS runtime's network for first sign-in.")?;
        self.reims(&["set", VM, "--audio", "true"]).map_err(|_| "RWSM couldn't enable audio for the macOS runtime.")?;
        if !self.restart_vm() { return Err("macOS didn't start after setup.".into()); }
        self.wait_signed_in()
    }

    fn make_account(&self, folder: &Path) -> Result<(), String> {
        // By force: Setup Assistant ignores the power button, and its disk has nothing to lose yet.
        let _ = self.reims(&["stop", VM, "--force"]);
        self.reims(&["set", VM, "--extra-args", &qemu::payload_args(folder, self.vm_dir())])
            .map_err(|_| "RWSM couldn't attach its setup files to Recovery. Save a diagnostic report.")?;
        // A runtime with macOS 27 keeps 26's OpenCore for Recovery: used for this start only.
        let has_27 = self.has_27();
        let mut switched = false;
        if has_27 && !self.runtime.starts_26() {
            let done = opencore::switch(self.vm_dir(), true);
            switched = done.is_ok();
            self.log(&match done {
                Ok(()) => "first-boot setup: Recovery with macOS 26's OpenCore (macOS 27 runtime)".into(),
                Err(why) => format!("first-boot setup: couldn't switch to macOS 26's OpenCore: {why}"),
            });
        }
        // Not with macOS 27: reims-ctl would make 26's image again under a name of its own.
        let boot_menu = !has_27 && self.reims(&["update-opencore", VM, "--boot-selection=true"]).is_ok();

        let mut done = Err("RWSM couldn't start macOS's recovery system to finish the setup.".to_string());
        if self.boot_recovery(boot_menu) {
            self.set("first_boot", 95.0, "Setting up macOS for RWSM", "Account, sign-in and remote access");
            let command = r#"P=$(dirname "$(ls /Volumes/*/rwsm-offline-setup.sh | head -1)") && { sh "$P/rwsm-offline-setup.sh" "$P" > /tmp/rwsm-offline.log 2>&1 || { tail -n 16 /tmp/rwsm-offline.log; sleep 15; false; }; }"#;
            if self.type_command(command, None) && self.wait_verdict(300, &|_| self.keep_picture("last-account-screen.ppm")) == Some(Verdict::Done) {
                // macOS's sync only queues the writes: give them time before QEMU ends.
                self.type_command("sync; sync", None);
                sleep(10_000);
                self.quit_qemu();
                done = Ok(());
            } else {
                done = Err("macOS couldn't be set up for RWSM.".into());
            }
        }
        let _ = self.reims(&["stop", VM, "--force"]);
        if boot_menu && self.reims(&["update-opencore", VM, "--boot-selection=false"]).is_err() {
            self.log("first-boot setup: couldn't turn the boot menu off again; it only delays each start by 5 s");
        }
        if switched {
            if let Err(why) = opencore::switch(self.vm_dir(), false) { self.log(&format!("first-boot setup: couldn't switch back to macOS 27's OpenCore: {why}")); }
        }
        // The everyday options from the first sign-in on, so that apps start fast without another restart.
        let _ = self.reims(&["set", VM, "--extra-args", &qemu::runtime_args(self.vm_dir())]);
        done
    }

    /// Clicks only a screen that is recognised twice at the same place, never just any blue button.
    fn click_setup_screen(&self) -> Option<Step> {
        let find = || self.screen().and_then(|p| screens::recognize(&p)).filter(|f| f.step.clickable());
        let first = find()?;
        sleep(500);
        find().filter(|f| f.step == first.step && (f.x - first.x).abs() <= 128 && (f.y - first.y).abs() <= 128)?;
        self.log(&format!("handling a recognised first-sign-in setup screen ({:?})", first.step));
        self.qmp().click(first.x, first.y).then_some(first.step)
    }

    /// Waits for RWSM's user on its desktop, and helps where macOS is known to hang.
    fn wait_signed_in(&self) -> Result<(), String> {
        self.set("first_boot", 96.0, "Starting macOS", "Finishing first sign-in");
        let slow = slow();
        let began = Instant::now();
        let new_install = !self.ready();
        // Remembers the one restart of a new installation, so that it can't happen again and again.
        let mark = self.vm_dir().join("rwsm-welcome-restart");
        let mut may_restart = new_install && !mark.exists();
        // When each thing began, in seconds.
        let (mut welcome, mut stalled, mut updating, mut buddy, mut blocked) = (None, None, None, None, None::<(Step, u64)>);
        // When each thing was last done.
        let (mut kept, mut probed, mut woken, mut told, mut clicked) = (None::<u64>, None::<u64>, None::<u64>, None::<u64>, 0);
        let (mut last_step, mut same_clicks) = (None, 0);
        let (mut stops, mut gpu_stops, mut unstuck, mut buddy_skips, mut last_skip) = (0, 0, false, 0, None::<u64>);
        let (mut login_checked, mut login_ready, mut login_restarted) = (false, false, false);
        while began.elapsed().as_secs() < 20 * 60 * slow {
            let t = began.elapsed().as_secs();
            let every = |last: Option<u64>, seconds| last.is_none_or(|l| t - l >= seconds);
            let since = |start: Option<u64>| start.map_or(0, |s| t - s);
            if !self.up() {
                sleep(3000);
                if !self.up() {
                    stops += 1;
                    if stops > 6 { return Err("The macOS runtime repeatedly stopped during first sign-in. Save a diagnostic report.".into()); }
                    self.log(&format!("runtime stopped during first sign-in; starting it again (attempt {stops})"));
                    // A GPU driver that crashes QEMU minutes into every start (Intel UHD 630) never gets better.
                    if let Some(fault @ (Fault::DriverCrash | Fault::DeviceLost)) = self.runtime.gpu_fault() {
                        self.log(&format!("the GPU stopped macOS ({})", fault.name()));
                        gpu_stops += 1;
                        if gpu_stops >= 2 && self.use_compatible(fault) { stops = 0; }
                    }
                    let _ = self.reims(&["start", VM]);
                    (welcome, stalled) = (None, None);
                    sleep(5000);
                    continue;
                }
            }
            if self.recover_stopped()? { (welcome, stalled) = (None, None); sleep(5000); continue; }
            if self.signed_in(8000) { self.log(&format!("first-boot setup: runtime reachable after {t} s")); return Ok(()); }
            self.now().detail = format!("Waiting for the macOS desktop; {} min elapsed.", t / 60);

            let picture = self.screen();
            if picture.is_some() && every(kept, 30) { kept = Some(t); self.keep_picture("last-signin-screen.ppm"); }
            let step = picture.as_ref().and_then(screens::recognize).map(|f| f.step);
            if picture.is_some_and(|p| p.lit() <= 0.05) && every(woken, 60) { woken = Some(t); self.qmp().wake(); }
            welcome = if step == Some(Step::WelcomePending) { welcome.or(Some(t)) } else { None };
            if t >= 30 && t - clicked >= 10 {
                clicked = t;
                if let Some(done) = self.click_setup_screen() {
                    if last_step == Some(done) { same_clicks += 1; } else { (last_step, same_clicks) = (Some(done), 1); }
                    if same_clicks < 6 { stalled = None; }
                    welcome = None;
                }
            }
            if t >= 30 && every(probed, 15) {
                probed = Some(t);
                let tell = every(told, 60);
                match self.guest(SIGN_IN_STATUS, 8000) {
                    Some((0, status)) => {
                        let status = status.trim();
                        // An account that is being set up isn't a stall: a restart would start that over.
                        if status.contains("uau=0") {
                            updating = None;
                            stalled = stalled.or(Some(t));
                        } else {
                            stalled = None;
                            let began = *updating.get_or_insert(t);
                            if !unstuck && t - began >= 90 {
                                unstuck = true;
                                self.log("UserAccountUpdater hung for 90 s during first sign-in; clearing hung updater so Finder can start");
                                self.guest(UNSTICK_ACCOUNT_UPDATER, 15_000);
                                updating = None;
                            }
                        }
                        let buddy_up = !status.contains("console=rwsm")
                            && (!status.contains("sa=0") || !status.contains("sb=0") || status.contains("console=_mbsetupuser") || step.is_some());
                        buddy = if buddy_up { buddy.or(Some(t)) } else { None };
                        if since(buddy) >= 45 && buddy_skips < 3 && every(last_skip, 120) {
                            buddy_skips += 1;
                            last_skip = Some(t);
                            self.log(&format!("Setup Assistant is running although setup marked it done ({status}); finishing it over SSH, attempt {buddy_skips}"));
                            if let Some(mut c) = ssh::command(&self.root, "ssh", 8) {
                                child::status_with_input(c.args([ssh::HOST, "sudo -n /bin/sh"]), SKIP_SETUP_ASSISTANT.as_bytes(), Duration::from_secs(30));
                            }
                            (buddy, stalled) = (None, None);
                        }
                        let at_login_window = !buddy_up && status.contains("console=root");
                        if auto_login_check_due(login_checked, at_login_window, since(stalled)) {
                            let login = password::restore_auto_login(&self.root);
                            login_checked = login != AutoLogin::Unavailable;
                            login_ready = matches!(login, AutoLogin::Ready | AutoLogin::Restored);
                            self.log(match login {
                                AutoLogin::Ready => "macOS is at the login window; automatic login is set up",
                                AutoLogin::Unavailable => "macOS is at the login window; automatic login couldn't be checked",
                                AutoLogin::PasswordRejected => "macOS is at the login window and doesn't accept the password RWSM saved",
                                AutoLogin::Restored => "macOS is at the login window without automatic login; set it up again and restarting macOS",
                            });
                            if login == AutoLogin::Restored { self.restart_macos(); (welcome, stalled) = (None, None); continue; }
                        }
                        if !may_restart && auto_login_restart_due(login_ready, login_restarted, at_login_window, since(stalled), 180 * slow) {
                            login_restarted = true;
                            self.log("still at the login window with automatic login set up; restarting macOS once");
                            self.restart_macos();
                            (welcome, stalled) = (None, None);
                            continue;
                        }
                        if tell { told = Some(t); self.log(&format!("first-sign-in waiting ({t} s): {status} screen={step:?}")); }
                    }
                    other => {
                        stalled = None;
                        if tell {   // why: a desktop can be up while this keeps failing
                            told = Some(t);
                            self.log(&format!("first-sign-in waiting ({t} s): no answer over SSH yet ({}) screen={step:?}", log::last_text_line(&other.unwrap_or_default().1, 300)));
                        }
                    }
                }
            }
            blocked = step.map(|s| blocked.filter(|(b, _)| *b == s).unwrap_or((s, t)));
            if may_restart {
                if let Some((step, _)) = blocked.filter(|(_, s)| t - s >= 360 * slow).filter(|_| !self.reachable(8000)) {
                    let _ = fs::write(&mark, "one forced restart: setup screen without SSH\n");
                    may_restart = false;
                    self.log(&format!("setup screen {step:?} unchanged for 6 minutes without SSH; restarting macOS once"));
                    self.restart_vm();
                    (blocked, welcome, stalled) = (None, None, None);
                    continue;
                }
                let (welcome_for, stalled_for) = (since(welcome), since(stalled));
                if sign_in_restart_due(may_restart, welcome_for, stalled_for) && (stalled_for >= 180 * slow || self.reachable(10_000)) {
                    // The account works, but macOS hangs before its desktop. One restart solves that on Tahoe.
                    let why = if welcome_restart_due(may_restart, welcome_for) { "final Welcome animation stalled for 120 s" } else { "SSH reachable for 180 s without desktop progress" };
                    fs::write(&mark, format!("one graceful restart: {why}\n")).map_err(|_| "RWSM couldn't save its setup recovery state. Save a diagnostic report.")?;
                    may_restart = false;
                    self.log(&format!("{why}; requesting one graceful macOS restart"));
                    self.restart_macos();
                    (welcome, stalled) = (None, None);
                    continue;
                }
            }
            sleep(5000);
        }
        if self.screen().is_some() { self.keep_picture("last-signin-screen.ppm"); }
        Err("macOS started, but RWSM couldn't sign in to it.".into())
    }

    fn finish(&self) -> Result<(), String> {
        self.set("finishing", 97.0, "Finishing up", "");
        let _ = self.reims(&["eject", VM]);
        let _ = self.reims(&["set", VM, "--network", "true"]);
        // macOS's own screen had a window while it installed. From now on it is never shown.
        let _ = self.reims(&["set", VM, "--env", "REIMS_VGPU_WINDOW=0"]);
        let host_mib = host::memory().0 >> 20;
        if host_mib >= 24 * 1024 && self.runtime.toml().contains("memory_mib = 8192") {   // the extra memory of create()
            let _ = self.reims(&["set", VM, "--memory", &format!("{}M", memory_mib(host_mib, ""))]);
        }
        fs::write(paths::config(&self.root, "runtime-ready.json"), "{\"runtime\":\"full\",\"vm\":\"rwsm-default\"}\n")
            .map_err(|_| "RWSM couldn't save that macOS is ready. Check free space, then try again.")?;
        let _ = fs::remove_file(self.installing_mark());
        // The running macOS still draws into the install window, which Windows' desktop made smaller than the
        // screen (1744x984 on a 1920x1080 one). Only a new start takes the screen's size.
        if self.up() {
            let _ = self.guest("sudo -n /sbin/shutdown -h now", 15_000);
            let _ = self.runtime.shutdown();
        }
        self.set("ready", 100.0, "macOS is ready", "");
        Ok(())
    }

    /// Everything, from wherever an earlier try stopped.
    fn install(&self) -> Result<(), String> {
        self.set("preparing", 1.0, "Checking this PC", "");
        self.check_pc()?;
        self.create()?;
        let mark = self.installing_mark();
        let old_log = || fs::read(self.root.join("logs\\provision.log")).map(|l| String::from_utf8_lossy(&l).into_owned()).unwrap_or_default();
        if !mark.exists() && !self.ready() && was_installing(&old_log()) {
            fs::write(&mark, "resuming installer launched by an older RWSM build\n").map_err(|_| "RWSM couldn't save the existing installation's recovery state.")?;
            self.log("retry: recovered an older installation checkpoint; preserving the existing disk instead of opening Recovery again");
        }
        if mark.exists() && !self.up() {
            self.log("retry: continuing the installation already launched on the existing disk");
            self.set_install_options();
            self.reims(&["start", VM]).map_err(|out| start_failure(&out, "The existing macOS installation couldn't be resumed. Save a diagnostic report."))?;
        }
        if self.up() {
            if self.reachable(10_000) {
                self.log("retry: existing macOS account is reachable; continuing first sign-in without reinstalling");
                self.wait_signed_in()?;
                return self.finish();
            }
            // Never prepare the disk again when an installed macOS waits at its first screen.
            if self.screen().is_some_and(|p| screens::recognize(&p).is_some()) {
                self.log("retry: installed macOS setup detected; preserving disk and continuing first sign-in");
                self.set_up_account()?;
                return self.finish();
            }
        }
        for attempt in 0.. {
            if mark.exists() {
                self.set("installing", 58.0, "Continuing macOS installation", "Using the installation already on this disk");
            } else {
                if !self.boot_installer()? { break; }
                self.start_installer()?;
            }
            if self.wait_installed()? { break; }
            if attempt == 2 { return Err("macOS kept restarting into Recovery instead of installing. Save a diagnostic report. Your downloaded installer is kept.".into()); }
            // QEMU's NVMe can time out under WHPX on some AMD PCs, which panics macOS back into Recovery
            // every time. The restart applies it.
            if attempt == 1 && self.reims(&["set", VM, "--disk-controller", "ahci"]).is_ok() {
                self.log("switching the disk to SATA for the last attempt");
                self.recovery_failed.store(true, Relaxed);
            }
            self.log("starting the installation again");
        }
        self.set_up_account()?;
        self.finish()
    }

    /// What can't work is said before a 20 GB download.
    fn check_pc(&self) -> Result<(), String> {
        if !ssh::tools_available() { return Err(ssh::TOOLS_MISSING.into()); }
        if !self.root.join("cache\\cargo\\bin\\reims-ctl.exe").exists() { return Err("RWSM's runtime components are missing. Reinstall RWSM.".into()); }
        if let Some(problem) = storage::path_problem(&self.root).or_else(|| storage::drive_problem(&self.root)) { return Err(problem); }
        if host::runtime_emulated() {
            self.log(&format!("runtime emulated by QEMU's TCG: setup waits {}x longer", slow()));
        } else {
            let whpx = host::probe_whpx(true);
            if let Some(problem) = host::whpx_unavailable_message(&whpx) { self.log("WHPX preflight failed"); return Err(problem); }
        }
        if !self.up() {
            if let Some(vm) = host::virtual_machine() { self.log(&format!("Windows runs in a virtual machine: {vm}")); }
            let gpu = host::probe_gpu();
            self.log(&format!("GPU: {}, {}", gpu.name, gpu.vulkan.map_or("no Vulkan driver".into(), |(a, b, _)| format!("Vulkan {a}.{b}"))));
            if gpu.vulkan.is_none() { return Err(start_failure(NO_VULKAN, "")); }
            // A runtime from before this check still asks for reims-vgpu, which refuses such a GPU.
            if self.runtime.installed() && graphics::below_floor(gpu.vulkan) { self.use_compatible(Fault::BelowFloor); }
            let needed = memory_mib(host::memory().0 >> 20, &self.runtime.toml());
            if !enough_memory(host::commit_available(), needed) {
                return Err(format!("Windows does not have enough available committed memory to start macOS ({needed} MiB needed, plus overhead). Close other apps or enable a system-managed Windows paging file, then try again. Downloaded installer files are kept."));
            }
        }
        if !self.ready() {
            // What is still to be written; a resumed setup needs only the rest.
            let p = self.plan();
            let still = if p.installer.is_some() { 0 } else { DOWNLOAD } + DISK_PEAK.saturating_sub(self.disk_size());
            if let Some(free) = p.free.filter(|&f| f < still) {
                return Err(format!("Not enough free space on {}: setup needs about {:.1} GB more, and {:.1} GB is free. Free some space or choose another drive. Afterwards the runtime uses about 20 GB.", p.drive, gb(still), gb(free)));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_painted_results() {
        let paint = |colour: [u8; 3], share: usize| {   // on Terminal's slate background
            let rgb = (0..100 * 90).flat_map(|i| if i < 9000 * share / 100 { colour } else { [38, 44, 56] }).collect();
            verdict(&Picture::new(100, 90, rgb).unwrap())
        };
        assert_eq!(paint([108, 170, 113], 50), Some(Verdict::Done));
        assert_eq!(paint([194, 54, 33], 50), Some(Verdict::Failed));
        assert_eq!(paint([180, 60, 175], 50), Some(Verdict::Garbled));
        assert_eq!(paint([108, 170, 113], 3), None);   // some green text isn't a result
        assert_eq!(paint([250, 250, 250], 60), None);
    }

    #[test]
    fn plans_with_the_installer_that_is_there() {
        let root = std::env::temp_dir().join(format!("rwsm-setup-{}", std::process::id()));
        fs::create_dir_all(root.join("runtime\\config")).unwrap();
        let setup = Setup::new(&root, Arc::new(Runtime::new(&root)));
        let plan = setup.plan_json("");
        assert_eq!((plan["reuse_installer"].as_bool(), plan["download_bytes"].as_u64(), plan["macos_name"].as_str()), (Some(false), Some(DOWNLOAD), Some("macOS Tahoe")));
        let file = root.join("macOS-Tahoe-26.7.3-25G342-offline-installer.img");
        fs::write(&file, "part").unwrap();
        assert!(setup.choose_installer(&file).unwrap_err().contains("incomplete"));
        assert!(setup.choose_installer(&root.join("other.img")).unwrap_err().contains("isn't a macOS offline installer"));
        assert_eq!(setup.begin(false).unwrap_err(), "Apple's license must be accepted before macOS can be installed.");
        assert_eq!((setup.busy(), setup.to_json()["state"].as_str()), (false, Some("idle")));
        fs::remove_dir_all(root).unwrap();
    }
}
