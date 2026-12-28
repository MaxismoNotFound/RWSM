//! macOS 27 (Settings > macOS 27), built from a running macOS 26 with Liberator's kit by scripts inside
//! macOS (src/rwsm-guest/macos27). 27 is laid down next to 26 in the same APFS container and starts by
//! itself with 26 still there: its OpenCore configuration is named RWSM27, and 26's boot entry is hidden for
//! that name only. Afterwards RWSM can switch between the two (opencore.rs), copy 26's apps into 27, and
//! remove 26 (about 60 GB) while keeping its Recovery.
//!
//! The build takes hours and can be continued: the step it reached is in runtime\config\macos27-build.json,
//! and an RWSM that starts with a build still marked running carries on from there.
use crate::graphics::GPU;
use crate::log::{self, Level};
use crate::runtime::{Runtime, State as Rt};
use crate::{host, opencore, paths, ssh};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

pub const BUILD_STATE: &str = "macos27-build.json";
/// What is known about the two systems, for Settings.
const REPORT: &str = "macos27.json";
const APPS_STATE: &str = "macos27-apps.json";
/// Here while a build runs.
const BUILD_MARKER: &str = "macos27-building";

const REMOVE_SCRIPT: &str = "rwsm27-remove-26.sh";
/// The scripts the build needs in macOS, all in one folder: rwsm27-build.sh calls the others.
const SCRIPTS: [&str; 7] = ["macos27\\rwsm27-build.sh", "macos27\\first-login-watchdog.sh", "macos27\\rwsm27-tune.sh", "macos27\\rwsm27-remove-26.sh",
    "macos27\\rwsm27-apps.sh", "macos27\\com.rwsm.firstlogin.plist", "provision\\rwsm-offline-setup.sh"];
const GUEST_FOLDER: &str = "Library/Caches/RWSM/macos27";
const BUILD: &str = "sudo -n bash ~/Library/Caches/RWSM/macos27/rwsm27-build.sh";
const APPS: &str = "sudo -n bash ~/Library/Caches/RWSM/macos27/rwsm27-apps.sh";

/// On the runtime's drive, for the restore image, the unpacked system and 27's volumes.
const NEEDED_GB: u64 = 100;
const IPSW: &str = "UniversalMac_27.2_26B123_Restore.ipsw";
const IPSW_BYTES: u64 = 25_595_669_503;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

#[derive(PartialEq)]
enum Kind { Windows, Guest, Background }
use Kind::*;

/// One step of the build: done by RWSM on Windows, by rwsm27-build.sh in one call, or by it in the
/// background and then asked for. `minutes`: give up after this long.
struct Step { id: &'static str, label: &'static str, kind: Kind, minutes: u32 }

const STEPS: [Step; 14] = [
    Step { id: "preflight", label: "Checking this PC", kind: Windows, minutes: 5 },
    Step { id: "workdisk", label: "Adding a temporary work disk", kind: Windows, minutes: 15 },
    Step { id: "prepare", label: "Preparing macOS 26", kind: Guest, minutes: 15 },
    Step { id: "sip", label: "Changing macOS 26's start-up settings", kind: Guest, minutes: 30 },
    Step { id: "fetch", label: "Downloading Liberator", kind: Background, minutes: 180 },
    Step { id: "collections", label: "Building macOS 27's kernel files", kind: Background, minutes: 360 },
    Step { id: "stage", label: "Preparing macOS 27's start-up files", kind: Guest, minutes: 30 },
    Step { id: "laydown", label: "Downloading and installing macOS 27 (27 GB)", kind: Background, minutes: 900 },
    Step { id: "install", label: "Installing Liberator into macOS 27", kind: Background, minutes: 180 },
    Step { id: "fixconfig", label: "Setting up RWSM's graphics for macOS 27", kind: Guest, minutes: 15 },
    Step { id: "data", label: "Setting up sign-in for macOS 27", kind: Guest, minutes: 30 },
    Step { id: "activate", label: "Switching the start-up disk to macOS 27", kind: Guest, minutes: 15 },
    Step { id: "firstboot", label: "Starting macOS 27 for the first time", kind: Windows, minutes: 90 },
    Step { id: "finish", label: "Finishing", kind: Windows, minutes: 60 },
];

fn step_index(id: &str) -> Option<usize> { STEPS.iter().position(|s| s.id == id) }

/// Whether a build in this state has made 27 the system that starts.
pub fn switched_over(build: &Value) -> bool { build["step"].as_str().and_then(step_index).is_none_or(|i| i >= step_index("activate").unwrap()) }

/// `sw_vers -productVersion` of macOS 27 or later.
pub fn is_27(version: &str) -> bool { ssh::leading_number::<u32>(version).is_some_and(|major| major >= 27) }

/// What a script said: the text after `tag` in each of its lines.
fn lines<'a>(out: &'a str, tag: &'a str) -> impl DoubleEndedIterator<Item = &'a str> { out.lines().filter_map(move |l| Some(l.split_once(tag)?.1)) }

#[derive(PartialEq, Debug)]
enum Answer { Ok { reboot: bool }, Running(String), Fail(String) }

/// The last "RWSM27-BUILD: OK|STARTED|RUNNING|FAIL <step> [detail]" about this step.
fn build_answer(out: &str, step: &str) -> Option<Answer> {
    lines(out, "RWSM27-BUILD: ").rev().find_map(|line| {
        let mut words = line.splitn(3, ' ');
        let (kind, id, detail) = (words.next()?, words.next()?, words.next().unwrap_or(""));
        if id != step { return None; }
        match kind {
            "OK" => Some(Answer::Ok { reboot: detail.split(' ').next() == Some("REBOOT") }),
            "STARTED" | "RUNNING" => Some(Answer::Running(detail.into())),
            "FAIL" => Some(Answer::Fail(detail.into())),
            _ => None,
        }
    })
}

/// `no_room` and `failed` name the apps left out.
#[derive(PartialEq, Debug)]
enum Apps { Running(String), Done { brought: u32, no_room: String, failed: String }, Fail(String) }

fn apps_answer(out: &str) -> Option<Apps> {
    lines(out, "RWSM27-APPS: ").rev().find_map(|line| {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "RUNNING" | "STARTED" => Some(Apps::Running(rest.into())),
            "FAIL" => Some(Apps::Fail(rest.into())),
            "DONE" => {
                let mut parts = rest.splitn(3, '|');
                let (count, no_room, failed) = (parts.next()?, parts.next()?, parts.next()?);
                Some(Apps::Done { brought: ssh::leading_number(count).unwrap_or(0), no_room: no_room.into(), failed: failed.into() })
            }
            _ => None,
        }
    })
}

/// What rwsm27-remove-26.sh found (without --apply it only lists) or did.
#[derive(Default, PartialEq, Debug)]
struct Removal { nothing: bool, frees_mb: u64, recovery_kept: bool, error: String }

fn removal(out: &str) -> Removal {
    let mut r = Removal::default();
    let (mut any, mut listed, mut volumes, mut done) = (false, false, false, false);
    let number = |line: &str, after: &str| line.split_once(after).and_then(|(_, n)| ssh::leading_number(n)).unwrap_or(0);
    for line in lines(out, "RWSM27-REMOVE26: ") {
        any = true;
        match line.split(' ').next().unwrap_or("") {
            "FAIL" => r.error = line.get(5..).filter(|t| !t.is_empty()).unwrap_or("macOS 26 couldn't be removed.").into(),
            "NOTHING" => r.nothing = true,
            "VOLUME" => volumes = true,
            "GROUP" => r.frees_mb = number(line, " frees "),
            "DRYRUN" => listed = true,
            "RECOVERY" => r.recovery_kept |= line.starts_with("RECOVERY restored"),
            "DONE" => { done = true; r.frees_mb = number(line, "freed "); }
            _ => {}
        }
    }
    if r.error.is_empty() && !(r.nothing || done || listed && volumes) {
        r.error = if any { "The removal stopped before it finished." } else { "macOS didn't run RWSM's removal script." }.into();
    }
    r
}

#[derive(Default)]
struct State {
    /// The build: its step, "running", "failed" or "done", and why it failed.
    step: String, state: String, error: String,
    /// What the current job is doing.
    detail: String,
    /// "build", "apps", "to26" or "to27" while busy, and why the last switch didn't work.
    busy: bool, job: &'static str, job_error: String,
    /// "checking" or "removing" while 26 is looked at.
    phase: &'static str,
}

pub struct Macos27 { root: PathBuf, runtime: Arc<Runtime>, watching: Arc<AtomicBool>, state: Mutex<State> }

type Outcome = Result<(), String>;

impl Macos27 {
    /// `watching`: macOS is up and RWSM sees its windows.
    pub fn new(root: &Path, runtime: Arc<Runtime>, watching: Arc<AtomicBool>) -> Arc<Macos27> {
        let saved = paths::saved(root, BUILD_STATE);
        let text = |key: &str| saved[key].as_str().unwrap_or("").to_string();
        let state = State { step: text("step"), state: text("state"), error: text("error"), detail: text("detail"), ..Default::default() };
        Arc::new(Macos27 { root: root.into(), runtime, watching, state: Mutex::new(state) })
    }

    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn busy(&self) -> bool { self.state().busy }
    /// 26 is being looked at or removed.
    pub fn checking(&self) -> bool { !self.state().phase.is_empty() }
    fn write(&self, name: &str, value: &Value) { let _ = fs::write(paths::config(&self.root, name), format!("{value}\n")); }
    fn note(&self, level: Level, text: &str) { log::both(&self.root, "runtime.log", level, "macos27", text); }
    fn detail(&self, text: &str) { self.state().detail = text.chars().take(200).collect(); }
    fn guest(&self, command: &str, timeout: Duration) -> String { ssh::text(&self.root, command, timeout) }

    pub fn build_json(&self) -> Value {
        let (on26, can_go_26) = (self.runtime.starts_26(), self.has_26());
        let s = self.state();
        let index = step_index(&s.step);
        json!({
            "busy": s.busy, "job": if s.busy { s.job } else { "" }, "job_error": s.job_error, "on26": on26, "can_go_26": can_go_26,
            "apps": paths::saved(&self.root, APPS_STATE), "step": s.step, "index": index.map_or(-1, |i| i as i32), "count": STEPS.len(),
            "label": index.map_or("", |i| STEPS[i].label), "state": s.state, "error": s.error, "detail": s.detail,
        })
    }

    pub fn status_json(&self) -> Value {
        let phase = self.state().phase;
        json!({ "busy": !phase.is_empty(), "phase": phase, "last": paths::saved(&self.root, REPORT) })
    }

    fn save(&self, step: &str, state: &str, error: &str) {
        let mut s = self.state();
        (s.step, s.state, s.error) = (step.into(), state.into(), error.into());
        s.detail.clear();
        self.write(BUILD_STATE, &json!({ "step": step, "state": state, "error": error }));
        drop(s);
        let level = if state == "failed" { Level::Error } else { Level::Info };
        self.note(level, &format!("macOS 27 build: {step} {state}{}{error}", if error.is_empty() { "" } else { ": " }));
    }

    /// Runs this in the background as the one job.
    fn begin(self: &Arc<Self>, job: &'static str, work: impl FnOnce(&Macos27) + Send + 'static) -> Outcome {
        {
            let mut s = self.state();
            if s.busy { return Err("RWSM is already working on macOS 27. Wait until it has finished.".into()); }
            (s.busy, s.job) = (true, job);
            s.job_error.clear();
            if job != "build" { s.detail.clear(); }
        }
        let me = self.clone();
        thread::spawn(move || {
            crate::win::keep_awake();
            work(&me);
            let mut s = me.state();
            s.busy = false;
            s.detail.clear();
        });
        Ok(())
    }

    /// Starts a build, or carries on from the step where the last one stopped or failed.
    pub fn build(self: &Arc<Self>) -> Outcome {
        let from = {
            let s = self.state();
            if s.state == "done" { return Err("macOS 27 is already built.".into()); }
            if s.state == "failed" || s.state == "running" { step_index(&s.step).unwrap_or(0) } else { 0 }
        };
        self.begin("build", move |me| {
            let marker = paths::config(&me.root, BUILD_MARKER);
            let _ = fs::write(&marker, "building\n");
            match me.run_build(from) {
                Ok(()) => me.save("finish", "done", ""),
                Err((step, error)) => me.save(step, "failed", if error.is_empty() { "The step stopped without a reason." } else { &error }),
            }
            let _ = fs::remove_file(marker);
        })
    }

    /// When RWSM starts: a build that was running when RWSM or Windows stopped.
    pub fn resume(self: &Arc<Self>) {
        let interrupted = self.state().state == "running";
        if interrupted { let _ = self.build(); }
    }

    fn run_build(&self, from: usize) -> Result<(), (&'static str, String)> {
        // Back on 26 after a first start of 27 that failed: the steps from there on need 27's files.
        if self.runtime.starts_26() {
            self.detail("Shutting down macOS");
            self.stop_macos().and_then(|_| self.runtime.switch_macos(false)).map_err(|e| (STEPS[from].id, e))?;
        }
        for step in &STEPS[from..] {
            self.save(step.id, "running", "");
            if step.kind == Windows {
                self.windows_step(step.id).map_err(|e| (step.id, e))?;
            } else if let Err(error) = self.guest_step(step) {
                // The step's whole output: the error shown is only its last lines.
                let out = self.guest(&format!("{BUILD} log {}", step.id), MINUTE);
                let folder = self.root.join("logs\\macos27");
                if !out.is_empty() && fs::create_dir_all(&folder).is_ok() {
                    let tail = &out.as_bytes()[out.len().saturating_sub(2 << 20)..];
                    let head = format!("Saved {} after the step failed: {error}\n\n", log::timestamp());
                    let _ = fs::write(folder.join(format!("{}.log", step.id)), [head.as_bytes(), tail].concat());
                }
                return Err((step.id, error));
            }
        }
        Ok(())
    }

    /// macOS's version once it answers.
    fn wait_ssh(&self, minutes: u32) -> Option<String> {
        let until = Instant::now() + MINUTE * minutes;
        while Instant::now() < until {
            if let Some(version) = self.version(20) { return Some(version); }
            sleep(10 * SECOND);
        }
        None
    }

    fn version(&self, seconds: u32) -> Option<String> {
        let (code, out) = ssh::exec(&self.root, "sw_vers -productVersion", SECOND * seconds)?;
        (code == 0 && !out.trim().is_empty()).then(|| out.trim().to_string())
    }

    /// Over SSH first: the power button alone can wait on a question nobody sees.
    fn power_off(&self) -> Outcome {
        self.guest("sudo -n shutdown -h now", 15 * SECOND);
        self.runtime.shutdown()
    }

    /// Never by force.
    fn stop_macos(&self) -> Outcome {
        let mut error = "macOS didn't shut down.".to_string();
        for _ in 0..3 {
            let now = self.runtime.status();
            if now.pid == 0 { return Ok(()); }
            if now.state == Rt::Paused { let _ = self.runtime.resume(); }
            match self.power_off() {
                Ok(()) if self.runtime.pid() == 0 => return Ok(()),
                Ok(()) => {}
                Err(e) => error = e,
            }
        }
        Err(error)
    }

    fn copy_scripts(&self) -> Outcome {
        if !ssh::ok(&self.root, &format!("mkdir -p ~/{GUEST_FOLDER}"), 30 * SECOND) { return Err("RWSM couldn't reach macOS over SSH.".into()); }
        for script in SCRIPTS {
            let file = self.root.join("src\\rwsm-guest").join(script);
            let name = script.rsplit('\\').next().unwrap();
            if !file.exists() { return Err(format!("RWSM's file {name} is missing; reinstall RWSM.")); }
            if !ssh::copy_in(&self.root, &file, &format!("{GUEST_FOLDER}/{name}")) { return Err(format!("RWSM couldn't copy {name} into macOS.")); }
        }
        Ok(())
    }

    fn guest_step(&self, step: &Step) -> Outcome {
        let until = Instant::now() + MINUTE * step.minutes;
        let version = self.wait_ssh(15).ok_or("macOS didn't answer over SSH.")?;
        if !is_27(&version) && !version.starts_with("26.") {
            return Err(format!("macOS 27 is built from macOS 26; this runtime runs macOS {version}."));
        }
        self.copy_scripts()?;
        if step.id == "laydown" { self.offer_windows_ipsw(); }
        let mut restarted = false;
        for attempt in 0.. {
            let out = self.guest(&format!("{BUILD} {}", step.id), if step.kind == Background { 2 * MINUTE } else { MINUTE * step.minutes });
            match build_answer(&out, step.id) {
                // macOS may still be starting (SSH up, sudo slow) or busy.
                None if attempt < 3 && Instant::now() < until => {
                    sleep(30 * SECOND);
                    self.wait_ssh(15);
                    continue;
                }
                None => return Err(format!("macOS didn't run RWSM's build script ({}).", start_of(&out))),
                Some(Answer::Fail(why)) => return Err(why),
                Some(Answer::Ok { reboot: false }) => return Ok(()),
                // sip: the relaxed setting applies from the next start, and then the step reports a plain OK.
                Some(Answer::Ok { reboot: true }) => {
                    if attempt >= 2 { return Err("macOS kept the old start-up setting after a restart.".into()); }
                    self.reboot()?;
                    self.wait_ssh(30).ok_or("macOS didn't come back after the restart.")?;
                    continue;
                }
                Some(Answer::Running(_)) => {}
            }
            loop {
                if Instant::now() > until { return Err("The step took far longer than expected.".into()); }
                sleep(30 * SECOND);
                let out = self.guest(&format!("{BUILD} status {}", step.id), MINUTE);
                match build_answer(&out, step.id) {
                    None if out.trim().is_empty() => self.detail("Waiting for macOS to answer"),
                    None => {}
                    Some(Answer::Running(what)) => self.detail(&what),
                    Some(Answer::Ok { .. }) => return Ok(()),
                    // macOS restarted under it (Windows slept, RWSM was closed): once more, it carries on from
                    // its own files.
                    Some(Answer::Fail(why)) if !restarted && why.contains("without a result") => { restarted = true; break; }
                    Some(Answer::Fail(why)) => return Err(why),
                }
            }
        }
        unreachable!()
    }

    fn reboot(&self) -> Outcome {
        self.detail("Restarting macOS");
        self.power_off()?;
        self.runtime.ensure_running()
    }

    fn windows_step(&self, id: &str) -> Outcome {
        let vm_dir = self.runtime.vm_dir();
        match id {
            "preflight" => {
                if !self.runtime.installed() || !paths::config(&self.root, "runtime-ready.json").exists() { return Err("Set up macOS first.".into()); }
                self.needs_gpu()?;
                let free = host::disk_space(vm_dir).map_or(0, |(free, _)| free) + self.runtime.work_disk_size();
                if free < NEEDED_GB << 30 {
                    return Err(format!("macOS 27 needs about {NEEDED_GB} GB free on the runtime's drive ({} GB free).", free >> 30));
                }
                self.runtime.ensure_running()?;
                let version = self.wait_ssh(20).ok_or("macOS didn't answer over SSH.")?;
                if is_27(&version) { return Err(format!("This runtime already runs macOS {version}.")); }
                if !version.starts_with("26.") { return Err(format!("macOS 27 is built from macOS 26; this runtime runs macOS {version}.")); }
                Ok(())
            }
            "workdisk" => {
                if self.runtime.has_work_disk() { return Ok(()); }
                self.detail("Shutting down macOS");
                self.power_off()?;
                self.keep_26s_opencore()?;
                self.runtime.set_work_disk(true)?;
                self.runtime.ensure_running()?;
                self.wait_ssh(30).map(drop).ok_or("macOS didn't come back with the work disk.".into())
            }
            "firstboot" => {
                if self.wait_ssh(1).is_some_and(|v| is_27(&v)) { return Ok(()); }   // continued after it started
                self.reboot()?;
                self.detail("macOS 27 starts slowly the first time (up to an hour on a hard disk)");
                let version = self.wait_ssh(90).ok_or("macOS 27 didn't finish starting.")?;
                if is_27(&version) { return Ok(()); }
                Err(format!("macOS {version} started instead of macOS 27. macOS 26 still works; send RWSM's diagnostics."))
            }
            _ => {   // finish
                let Some(version) = self.wait_ssh(30).filter(|v| is_27(v)) else {
                    // Finished already, macOS just isn't up.
                    return if self.runtime.has_work_disk() { Err("macOS 27 isn't running.".into()) } else { Ok(()) };
                };
                self.detail("Tuning macOS 27");
                let _ = fs::write(self.root.join("logs\\macos27-tune.log"), self.guest("sudo -n bash /Library/RWSM/rwsm27-tune.sh", 30 * MINUTE));
                self.detail("Removing the work disk");
                self.power_off()?;
                self.runtime.set_work_disk(false)?;
                self.report_start(false, &version);
                let _ = self.runtime.ensure_running();
                Ok(())
            }
        }
    }

    fn needs_gpu(&self) -> Outcome {
        if self.runtime.graphics() == GPU { Ok(()) } else { Err("macOS 27 needs GPU acceleration. Switch Settings > Graphics to GPU first.".into()) }
    }

    /// The build makes 27's configuration the active one. After a GPU driver update the image in use is
    /// reims-ctl's raw opencore.img and the qcow2 is older: that one is kept as well, for starting 26 again.
    fn keep_26s_opencore(&self) -> Outcome {
        let vm_dir = self.runtime.vm_dir();
        let toml = self.runtime.toml();
        let active = opencore::image(&toml);
        let lost = "RWSM couldn't keep a copy of macOS 26's start-up files.";
        if opencore::is_raw(active) && active != "opencore-26.img" && vm_dir.join(active).exists()
            && !opencore::copy_whole(&vm_dir.join(active), &vm_dir.join("opencore-26.img")) { return Err(lost.into()); }
        let recovery = vm_dir.join(opencore::RECOVERY);
        let from = if active.is_empty() || opencore::is_raw(active) { "opencore.qcow2" } else { active };
        if !recovery.exists() && !opencore::copy_whole(&vm_dir.join(from), &recovery) { return Err(lost.into()); }
        Ok(())
    }

    /// The restore image from Windows' Downloads folder, when it is there, so that macOS doesn't download it.
    fn offer_windows_ipsw(&self) {
        let Some(file) = crate::shell::known_folder(&windows::Win32::UI::Shell::FOLDERID_Downloads).map(|d| d.join(IPSW)) else { return };
        if !fs::metadata(&file).is_ok_and(|m| m.len() == IPSW_BYTES) { return; }
        let root = &self.root;
        let folder = "/Volumes/RWSMWork/ipsw-from-windows";
        // Downloaded in macOS or copied already.
        if ssh::ok(root, &format!("test \"$(sudo -n stat -f %z /Volumes/RWSMWork/laydown/{IPSW})\" = {IPSW_BYTES}"), 30 * SECOND)
            || ssh::ok(root, &format!("test \"$(stat -f %z {folder}/{IPSW})\" = {IPSW_BYTES}"), 30 * SECOND)
            || !ssh::ok(root, &format!("sudo -n mkdir -p {folder} && sudo -n chown rwsm {folder}"), 30 * SECOND) { return; }
        self.detail("Copying macOS 27 from Windows' Downloads folder");
        ssh::copy_in(root, &file, &format!("{folder}/{IPSW}"));   // checked by size, then by SHA-256, in macOS
    }

    /// 27 runs and 26's volumes are still there.
    fn has_26_volumes(&self) -> bool {
        if !self.runtime.is_macos27() { return false; }
        let report = paths::saved(&self.root, REPORT);
        // An answer from before 27 first ran says nothing.
        report["removed"] != true && !(report["macos27"] == true && report["has26"] == false && report["error"] == "")
    }

    /// 27's runtime still has 26 and the files that start it.
    fn has_26(&self) -> bool { self.has_26_volumes() && opencore::kept(self.runtime.vm_dir(), "26").is_some() }

    fn recovery_file(&self) -> bool { self.runtime.vm_dir().join(opencore::RECOVERY).exists() }

    /// Both are on the disk, and this one starts.
    fn report_start(&self, is26: bool, version: &str) {
        self.write(REPORT, &json!({ "checked": true, "macos27": !is26, "version": version, "has26": true, "frees_mb": 0, "removed": false,
            "recovery_kept": false, "recovery_file": self.recovery_file(), "error": "" }));
    }

    /// Changes which one starts and checks that it did; if it didn't come up, the one before starts again.
    pub fn switch(self: &Arc<Self>, to26: bool) -> Outcome {
        if to26 && !self.has_26() { return Err("macOS 26 isn't on this runtime's disk any more.".into()); }
        if !to26 && !self.runtime.starts_26() { return Err("This runtime already starts macOS 27.".into()); }
        if !to26 { self.needs_gpu()?; }
        let job = if to26 { "to26" } else { "to27" };
        self.begin(job, move |me| {
            let error = me.run_switch(to26).err().unwrap_or_default();
            me.end_job(job, error);
        })
    }

    fn end_job(&self, job: &str, error: String) {
        let level = if error.is_empty() { Level::Info } else { Level::Error };
        self.note(level, &format!("macOS 27 {job}: {}", if error.is_empty() { "done" } else { &error }));
        self.state().job_error = error;
    }

    fn run_switch(&self, to26: bool) -> Outcome {
        let (name, other) = if to26 { ("macOS 26", "macOS 27") } else { ("macOS 27", "macOS 26") };
        let before = fs::read(paths::config(&self.root, REPORT)).ok();
        self.detail("Shutting down macOS");
        if let Err(e) = self.stop_macos().and_then(|_| self.runtime.switch_macos(to26)) {
            let _ = self.runtime.ensure_running();
            return Err(e);
        }
        self.report_start(to26, "");
        self.detail(&format!("Starting {name}"));
        let started = self.runtime.ensure_running()
            .and_then(|_| self.wait_ssh(if to26 { 30 } else { 60 }).ok_or(format!("{name} didn't finish starting.")))
            .and_then(|version| if is_27(&version) != to26 { Ok(version) } else { Err(format!("macOS {version} started instead of {name}.")) });
        let error = match started {
            Ok(version) => { self.report_start(to26, &version); return Ok(()); }
            Err(e) => e,
        };
        self.detail(&format!("Starting {other} again"));
        self.stop_macos().and_then(|_| self.runtime.switch_macos(!to26)).map_err(|e| format!("{error} RWSM couldn't go back: {e}"))?;
        match before {
            Some(report) => { let _ = fs::write(paths::config(&self.root, REPORT), report); }
            None => self.report_start(!to26, ""),
        }
        let _ = self.runtime.ensure_running();
        Err(format!("{error} RWSM went back to {other}."))
    }

    /// Copies the apps of macOS 26 that 27 doesn't have into 27.
    pub fn bring_apps(self: &Arc<Self>) -> Outcome {
        if !self.runtime.is_macos27() { return Err("Start macOS 27 first.".into()); }
        if !self.has_26_volumes() { return Err("macOS 26 isn't on this runtime's disk any more.".into()); }
        if !self.watching.load(Ordering::Relaxed) { return Err("Start macOS first.".into()); }
        self.begin("apps", |me| {
            // macOS was shut down meanwhile: no result is written, so RWSM tries again by itself the next
            // time macOS 27 runs. What was copied stays.
            let Some(result) = me.run_apps() else { return me.end_job("apps", "macOS stopped before its apps were copied.".into()) };
            let (ok, brought, no_room, failed, error) = match &result {
                Ok((brought, no_room, failed)) => (true, *brought, no_room.as_str(), failed.as_str(), ""),
                Err(e) => (false, 0, "", "", e.as_str()),
            };
            me.write(APPS_STATE, &json!({ "ok": ok, "brought": brought, "no_room": no_room, "failed": failed, "error": error }));
            me.note(if ok { Level::Info } else { Level::Warn }, &format!("macOS 27 apps: {brought} brought; no room: {no_room}; failed: {failed}; {error}"));
        })
    }

    /// Once per runtime, by itself: apps from before the build would only fail to open.
    pub fn bring_apps_if_due(self: &Arc<Self>) {
        if self.busy() || !self.watching.load(Ordering::Relaxed) || paths::config(&self.root, APPS_STATE).exists() { return; }
        let report = paths::saved(&self.root, REPORT);
        if report["macos27"] == true && report["has26"] == true { let _ = self.bring_apps(); }
    }

    /// None: macOS stopped. Ok: how many were brought, and those left out for room or that failed.
    fn run_apps(&self) -> Option<Result<(u32, String, String), String>> {
        if let Err(e) = self.copy_scripts() { return Some(Err(e)); }
        // What is copied grows the runtime's file on Windows: 30 GB stay free on its drive.
        let most = host::disk_space(self.runtime.vm_dir()).map_or(0, |(free, _)| free >> 30).saturating_sub(30);
        let out = self.guest(&format!("{APPS} start {most}"), 2 * MINUTE);
        match apps_answer(&out) {
            Some(Apps::Running(_)) => {}
            Some(Apps::Fail(why)) if !why.is_empty() => return Some(Err(why)),
            _ => return Some(Err(format!("macOS didn't run RWSM's script ({}).", start_of(&out)))),
        }
        let until = Instant::now() + 6 * 60 * MINUTE;
        let mut silent = 0;
        while Instant::now() < until {
            sleep(10 * SECOND);
            match apps_answer(&self.guest(&format!("{APPS} status"), MINUTE)) {
                None => {
                    silent += 1;
                    if self.runtime.pid() == 0 || silent > 60 { return None; }
                }
                Some(Apps::Running(what)) => { silent = 0; self.detail(&what); }
                Some(Apps::Done { brought, no_room, failed }) => return Some(Ok((brought, no_room, failed))),
                Some(Apps::Fail(why)) => return Some(Err(why)),
            }
        }
        Some(Err("Copying took far longer than expected.".into()))
    }

    /// Looks what removing 26 would free, or removes it (`apply`), keeps its Recovery and has the space given
    /// back to Windows the next time macOS is idle.
    pub fn check_26(self: &Arc<Self>, apply: bool) -> Outcome {
        if !self.watching.load(Ordering::Relaxed) { return Err("Start macOS first.".into()); }
        // Recovery is how RWSM repairs a runtime it can't sign in to.
        if apply && !self.recovery_file() {
            return Err(format!("This runtime has no Recovery start-up file ({}), so macOS 26 stays.", opencore::RECOVERY));
        }
        {
            let mut s = self.state();
            if s.busy { return Err("RWSM is still working on macOS 27. Try again when it has finished.".into()); }
            if !s.phase.is_empty() { return Err("macOS 27 is already being checked or changed.".into()); }
            s.phase = if apply { "removing" } else { "checking" };
        }
        let me = self.clone();
        thread::spawn(move || {
            let version = me.version(30).unwrap_or_default();
            let on27 = is_27(&version);
            let r = if on27 { me.run_removal(apply) } else { Removal { nothing: true, ..Default::default() } };
            let found = r.error.is_empty() && !r.nothing;
            if apply && found { let _ = fs::write(paths::config(&me.root, "compact-pending"), "asked\n"); }
            me.write(REPORT, &json!({ "checked": true, "macos27": on27, "version": version, "has26": on27 && found && !apply, "frees_mb": r.frees_mb,
                "removed": apply && found, "recovery_kept": r.recovery_kept, "recovery_file": me.recovery_file(), "error": r.error }));
            me.state().phase = "";
        });
        Ok(())
    }

    fn run_removal(&self, apply: bool) -> Removal {
        let script = self.root.join("src\\rwsm-guest\\macos27").join(REMOVE_SCRIPT);
        if !ssh::copy_in(&self.root, &script, &format!("Library/Caches/RWSM/{REMOVE_SCRIPT}")) {
            return Removal { error: "RWSM couldn't copy its removal script into macOS.".into(), ..Default::default() };
        }
        // Deleting 60 GB of volumes takes ~4 minutes on a settled system, ~20 while macOS is still starting.
        let (flag, minutes) = if apply { (" --apply", 60) } else { ("", 5) };
        removal(&self.guest(&format!("sudo -n bash ~/Library/Caches/RWSM/{REMOVE_SCRIPT}{flag}"), MINUTE * minutes))
    }
}

fn start_of(out: &str) -> String { out.trim_end().chars().take(160).collect() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_the_build_script() {
        let ok = |reboot| Some(Answer::Ok { reboot });
        for (out, step, want) in [
            ("x\nRWSM27-BUILD: STARTED fetch\n", "fetch", Some(Answer::Running("".into()))),
            ("RWSM27-BUILD: OK sip REBOOT\r\n", "sip", ok(true)), ("RWSM27-BUILD: OK sip\n", "sip", ok(false)),
            ("RWSM27-BUILD: RUNNING laydown copying system\nRWSM27-BUILD: FAIL laydown exit 3: no space\n", "laydown", Some(Answer::Fail("exit 3: no space".into()))),
            ("RWSM27-BUILD: OK fetch\n", "stage", None), ("RWSM27-BUILD: MAYBE stage\n", "stage", None),
        ] {
            assert_eq!(build_answer(out, step), want, "{out}");
        }
        assert!(switched_over(&Value::Null) && switched_over(&json!({"step": "activate"})) && !switched_over(&json!({"step": "data"})));
        assert!(is_27("27.2\n") && is_27("28.0") && !is_27("26.7.3") && !is_27("") && !is_27("x27"));
    }

    #[test]
    fn understands_the_apps_script() {
        assert_eq!(apps_answer("RWSM27-APPS: RUNNING Discord (2 of 9)\r\n"), Some(Apps::Running("Discord (2 of 9)".into())));
        assert_eq!(apps_answer("x\nRWSM27-APPS: DONE 12|Xcode, Big App|\n"),
            Some(Apps::Done { brought: 12, no_room: "Xcode, Big App".into(), failed: "".into() }));
        assert_eq!(apps_answer("RWSM27-APPS: FAIL macOS 26's disk wasn't found\n"), Some(Apps::Fail("macOS 26's disk wasn't found".into())));
        assert_eq!(apps_answer("bash: no such file\n"), None);
    }

    #[test]
    fn understands_the_removal_script() {
        // Real output (2026-12-08), first only listing, then with --apply.
        assert_eq!(removal("RWSM27-REMOVE26: VOLUME Data disk3s1 \"MacintoshHD - Data\" 94C4432F-A37B-4F2C-B169-604B81868D0A 48444 MB\n\
            RWSM27-REMOVE26: GROUP 94C4432F-A37B-4F2C-B169-604B81868D0A frees 61081 MB\nRWSM27-REMOVE26: DRYRUN pass --apply to delete\n"),
            Removal { frees_mb: 61081, ..Default::default() });
        assert_eq!(removal("RWSM27-REMOVE26: GROUP 94C4 frees 61081 MB\r\nRWSM27-REMOVE26: RECOVERY kept 1409 MB\r\n\
            RWSM27-REMOVE26: RECOVERY restored\r\nRWSM27-REMOVE26: DONE freed 61081 MB\r\n"),
            Removal { frees_mb: 61081, recovery_kept: true, ..Default::default() });
        assert_eq!(removal("RWSM27-REMOVE26: NOTHING macOS 26 is already gone\n"), Removal { nothing: true, ..Default::default() });
        assert_eq!(removal("RWSM27-REMOVE26: FAIL not running macOS 27 (found 26.7.3)\n").error, "not running macOS 27 (found 26.7.3)");
        assert!(removal("RWSM27-REMOVE26: GROUP X frees 10 MB\n").error.contains("before it finished"));   // the connection dropped
        assert!(removal("zsh: command not found\n").error.contains("didn't run"));
    }
}
