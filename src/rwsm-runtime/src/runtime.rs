//! The one owner of the macOS runtime: every start and stop goes through vm/launch.rs, so there is one
//! definition of it (vm.toml).
//!
//! A snapshot of its memory isn't possible (the GPU device's state lives in the PC's GPU), so RWSM keeps
//! the runtime warm: running while an app is open, paused (no CPU used, resumes at once) when none is, and
//! shut down after a longer idle time, which frees its memory. The next app then boots macOS.
use crate::graphics::{self, Action, Fault, COMPATIBLE, GPU};
use crate::log::{self, Level};
use crate::win::Handle;
use crate::vm::{self, config::Toml, image::{self, Disk}, launch};
use crate::{opencore, paths, qemu, qmp, ssh};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::Threading::*;

pub const VM: &str = "rwsm-default";
const NOT_INSTALLED: &str = "The macOS runtime isn't installed.";
const SETTING_UP: &str = "macOS is still being set up.";
pub const HAS_27: &str = "This Mac runs macOS 27, which this version of RWSM can't run. Nothing on it was changed. Install RWSM 0.2.9 again to use it, or to go back to macOS 26 in Settings before you update.";
/// How far the build of macOS 27 got.
const BUILD_27: &str = "macos27-build.json";
const REPLY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State { NotInstalled, Off, Starting, Running, Paused, Stopping }

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::NotInstalled => "not_installed",
            State::Off => "stopped",
            State::Starting => "starting",
            State::Running => "ready",
            State::Paused => "paused",
            State::Stopping => "stopping",
        }
    }
}

/// `private_mb` is the engine's own memory (macOS's is mapped apart): what a leak grows.
pub struct Status { pub state: State, pub pid: u32, pub working_set_mb: u64, pub private_mb: u64 }

pub struct Runtime { root: PathBuf, vm_dir: PathBuf, one: Mutex<()>, stops: AtomicU32 }

/// Held while macOS is being shut down: until the engine ends it still says "running", with the desktop already gone.
pub struct Stopping<'a>(&'a AtomicU32);
impl Drop for Stopping<'_> { fn drop(&mut self) { self.0.fetch_sub(1, Relaxed); } }

/// Windows' main screen as it is set now.
fn screen_mode() -> DEVMODEW {
    unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode);
        mode
    }
}

/// The size of Windows' main screen in pixels.
pub fn screen_size() -> (u32, u32) { let mode = screen_mode(); (mode.dmPelsWidth, mode.dmPelsHeight) }

/// How many pictures a second Windows' main screen shows.
fn screen_rate() -> u32 {
    let mut timing: DWM_TIMING_INFO = unsafe { std::mem::zeroed() };
    timing.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
    unsafe { DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut timing); }
    let exact = timing.rateRefresh;
    whole_rate(screen_mode().dmDisplayFrequency, exact.uiNumerator as f64 / exact.uiDenominator as f64)
}

/// `mode`: the screen's rate without its fraction, so 179 for a screen of 180 Hz; 0 and 1 mean that it is unknown. `exact`: the rate at which Windows draws, which can be another screen's.
fn whole_rate(mode: u32, exact: f64) -> u32 {
    let near = exact.round();
    if mode < 2 { 60 } else if (near - mode as f64).abs() <= 1.0 { near as u32 } else { mode }
}

/// This PC's screen, "<width>x<height>", when macOS can have that size.
fn windows_screen() -> Option<String> {
    let (w, h) = screen_size();
    ((1024..=7680).contains(&w) && (720..=4320).contains(&h) && w * h <= 33_554_432).then(|| format!("{w}x{h}"))
}

/// The Mac's hidden desktop while its apps have windows of their own on Windows: large enough to have them side by side, so that each
/// is whole in macOS's picture. Two columns of 1920 points with room for their shadows, and as many pixels as the engine can compare.
pub const APP_DESKTOP: (i32, i32) = (4096, 4080);

/// Whether a Mac with a screen of this size gets it as well. From 3840 pixels on macOS draws a sharp HiDPI desktop, which a large one can't be.
fn wants_app_desktop(size: &str) -> bool {
    size.split_once('x').and_then(|(w, h)| Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?))).is_some_and(|(w, h)| w < 3840 && h < 2160)
}

impl Runtime {
    pub fn new(root: &Path) -> Runtime { Runtime { root: root.into(), vm_dir: vm::dir(root, VM), one: Mutex::new(()), stops: AtomicU32::new(0) } }

    pub fn mark_stopping(&self) -> Stopping<'_> { self.stops.fetch_add(1, Relaxed); Stopping(&self.stops) }
    pub fn stopping(&self) -> bool { self.stops.load(Relaxed) > 0 }

    pub fn vm_dir(&self) -> &Path { &self.vm_dir }
    pub fn installed(&self) -> bool { self.vm_dir.join("vm.toml").exists() }
    pub fn qmp(&self) -> qmp::Client { qmp::Client::new(self.vm_dir.join("qmp.sock")) }
    pub fn toml(&self) -> String { opencore::vm_toml(&self.vm_dir) }

    fn lock(&self) -> MutexGuard<'_, ()> { self.one.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn note(&self, level: Level, area: &str, text: &str) { log::both(&self.root, "runtime.log", level, area, text); }

    /// Changes vm.toml; `what` is for the log.
    pub fn change(&self, what: &str, edit: impl FnOnce(&mut Toml)) -> Result<(), String> {
        let done = vm::config::change(&self.vm_dir, edit);
        log::append(&self.root, "runtime.log", &format!("vm.toml: {what}{}", done.as_ref().err().map_or(String::new(), |why| format!(": {why}"))));
        done
    }

    /// Changes what draws macOS: its drivers in the boot image, then vm.toml. macOS must be off.
    pub fn use_graphics(&self, mode: &str) -> Result<(), String> {
        Toml::read(&self.vm_dir).and_then(|toml| vm::bootimage::update(&self.root, &self.vm_dir, &toml, mode, None))
            .and_then(|_| self.change(&format!("graphics {mode}"), |t| t.set("", "graphics", mode)))
            .inspect_err(|why| self.note(Level::Error, "runtime", &format!("the graphics couldn't be changed to {mode}: {why}")))
    }

    /// The engine's process id, 0 when it isn't running.
    pub fn pid(&self) -> u32 { launch::pid(&self.root, VM) }

    pub fn status(&self) -> Status {
        let mut s = Status { state: State::NotInstalled, pid: 0, working_set_mb: 0, private_mb: 0 };
        if !self.installed() { return s; }
        s.pid = self.pid();
        if s.pid == 0 { s.state = State::Off; return s; }
        s.state = match self.qmp().status(Duration::from_millis(1500)).as_deref() {
            Some("running") => State::Running,
            Some("paused") => State::Paused,
            Some("shutdown") => State::Stopping,
            _ => State::Starting,
        };
        unsafe {
            if let Some(process) = Handle::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, s.pid)) {
                let mut memory: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
                memory.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                if GetProcessMemoryInfo(process.0, (&raw mut memory).cast(), memory.cb) != 0 {
                    s.working_set_mb = (memory.WorkingSetSize >> 20) as u64;
                    s.private_mb = (memory.PrivateUsage >> 20) as u64;
                }
            }
        }
        s
    }

    pub fn pause(&self) -> Result<(), String> {
        let _one = self.lock();
        self.qmp().execute(r#"{"execute":"stop"}"#, REPLY).map(drop).map_err(|_| "The runtime isn't running.".into())
    }

    pub fn resume(&self) -> Result<(), String> {
        let _one = self.lock();
        self.qmp().execute(r#"{"execute":"cont"}"#, REPLY).map(drop).map_err(|_| "The runtime isn't running.".into())
    }

    /// Resumes a paused runtime or boots one.
    pub fn ensure_running(&self) -> Result<(), String> {
        let state = self.status().state;
        if state == State::NotInstalled { return Err(NOT_INSTALLED.into()); }
        // Two engines on one disk would end macOS's.
        if paths::setup_running(&self.root) { return Err(SETTING_UP.into()); }
        match state {
            State::Running | State::Starting => return Ok(()),
            State::Paused => {
                self.resume()?;
                sleep(Duration::from_millis(250));
                if self.status().state != State::Paused { return Ok(()); }
                return Err("The macOS runtime remains paused. Save a diagnostic report in Settings.".into());
            }
            _ => {}
        }
        if self.is_macos27() { return Err(HAS_27.into()); }
        let _one = self.lock();
        // The process id may now belong to another program. Its file is kept for diagnostics; it never
        // prevents a start or gets an unrelated process stopped.
        let pid_file = self.vm_dir.join("qemu.pid");
        if pid_file.exists() && self.pid() == 0 {
            if self.qmp().status(Duration::from_millis(500)).is_some() {
                return Err("The runtime process identity couldn't be verified. Save a diagnostic report.".into());
            }
            fs::rename(&pid_file, self.vm_dir.join(format!("qemu.pid.stale-{}", crate::win::ticks())))
                .map_err(|_| "RWSM couldn't preserve the stale runtime process record.")?;
        }
        if self.follows_windows_screen() {
            if let Some(size) = windows_screen() { self.save_resolution(&size).map_err(|_| "RWSM couldn't apply this PC's screen size to macOS.")?; }
        }
        let rate = screen_rate();
        let _ = self.change(&format!("{rate} Hz"), |t| t.set("display", "refresh_rate", rate as i64));   // without it macOS has 60 Hz
        let large = wants_app_desktop(&self.resolution());   // the engine offers it only on a graphics card
        let _ = self.change(&format!("large desktop for app windows: {large}"), |t| if large { t.set("display", "app_desktop", format!("{}x{}", APP_DESKTOP.0, APP_DESKTOP.1)) } else { t.remove("display", "app_desktop") });
        self.apply_profile();
        self.ensure_free_ssh_port();
        let Err(out) = launch::start(&self.root, VM) else { return Ok(()) };
        if let Some(fault) = self.refusal(&out).filter(|_| self.graphics() == GPU && self.use_graphics(COMPATIBLE).is_ok()) {
            self.record_fallback(fault);
            if launch::start(&self.root, VM).is_ok() { return Ok(()); }
        }
        Err("The macOS runtime didn't start.".into())
    }

    /// Why the GPU kept macOS from starting. Compatible graphics get around it.
    pub fn refusal(&self, out: &str) -> Option<Fault> {
        graphics::fault_in_log(&(out.to_string() + &self.qemu_log(64 << 10))).filter(|&f| graphics::action(f, 0) == Action::UseCompatible)
    }

    /// Whether the runtime can be changed now.
    fn changeable(&self) -> Result<(), String> {
        if !self.installed() { return Err(NOT_INSTALLED.into()); }
        if paths::setup_running(&self.root) { return Err(SETTING_UP.into()); }
        Ok(())
    }

    /// CPU cores and memory in MiB.
    pub fn resources(&self) -> (u32, u64) {
        let toml = self.toml();
        let number = |key| graphics::toml_value(&toml, "", key).and_then(ssh::leading_number::<u64>);
        (number("cpus").filter(|n| (1..=64).contains(n)).unwrap_or(4) as u32, number("memory_mib").filter(|&n| n >= 1024).unwrap_or(5120))
    }

    /// From the next start on, as is the screen size.
    pub fn set_resources(&self, cpus: u32, memory_mib: u64) -> Result<(), String> {
        self.changeable()?;
        let _one = self.lock();
        self.change(&format!("{cpus} CPUs, {memory_mib} MiB"), |t| { t.set("", "cpus", cpus as i64); t.set("", "memory_mib", memory_mib as i64); })
            .map_err(|_| "RWSM couldn't save the runtime's resources.".into())
    }

    /// The Mac's screen, "<width>x<height>". macOS draws a sharp HiDPI desktop on its own from 3840 pixels wide.
    pub fn resolution(&self) -> String { graphics::toml_text(&self.toml(), "display", "resolution").unwrap_or("1920x1080").into() }

    /// It takes the size of Windows' screen at every start; so do runtimes from before this was a choice.
    pub fn follows_windows_screen(&self) -> bool {
        fs::read_to_string(self.vm_dir.join("rwsm-display-mode")).ok().is_none_or(|mode| mode.trim() != "override")
    }

    fn save_resolution(&self, size: &str) -> Result<(), String> {
        self.change(&format!("screen {size}"), |t| t.set("display", "resolution", size))
    }

    /// "<width>x<height>", or "native" to follow Windows' screen.
    pub fn set_resolution(&self, size: &str) -> Result<(), String> {
        self.changeable()?;
        let _one = self.lock();
        let native = size == "native";
        let size = if native { windows_screen().ok_or("This PC's screen size isn't supported.")? } else { size.into() };
        self.save_resolution(&size).map_err(|_| "RWSM couldn't save the Mac screen size.")?;
        fs::write(self.vm_dir.join("rwsm-display-mode"), if native { "native\n" } else { "override\n" })
            .map_err(|_| "RWSM couldn't save the screen size preference.".into())
    }

    /// Only while the runtime is off: the engine itself holds the port while it runs.
    pub fn ensure_free_ssh_port(&self) {
        if self.pid() != 0 { return; }
        let current = ssh::port(&self.root);
        if ssh::port_free(current) { return; }
        let Some(next) = ssh::free_port(current).filter(|&p| p != current) else { return };
        if self.change(&format!("SSH port {next}"), |t| t.set("network", "ssh_port", next as i64)).is_ok() {
            self.note(Level::Info, "runtime", &format!("SSH port {current} is used by another program; the runtime now uses {next}"));
        }
    }

    fn save_extra_args(&self) -> Result<(), String> {
        self.change("the runtime's options", |t| t.set_list("", "extra_args", &qemu::runtime_args(&self.vm_dir)))
    }

    /// RWSM's settings for the VM, before each start. They are checked against vm.toml itself: setup
    /// replaces the extra arguments, so a marker file could claim options that are gone.
    fn apply_profile(&self) {
        if !qemu::has_runtime_args(&self.toml(), &self.vm_dir) { let _ = self.save_extra_args(); }
    }

    /// Writes the disk's image again without its free space and compressed (~25 GB of data in ~10 GB); takes
    /// minutes. The old file stays until the new one is complete and checked. Gives the size before and after.
    pub fn compact(&self) -> Result<(u64, u64), String> {
        let _one = self.lock();
        if self.pid() != 0 { return Err("The runtime must be stopped first.".into()); }
        let file = |name| self.vm_dir.join(name);
        let (disk, temp, old) = (file("disk.qcow2"), file("disk.compact.qcow2"), file("disk.old.qcow2"));
        let size = |path: &Path| fs::metadata(path).map(|m| m.len());
        let before = size(&disk).map_err(|_| "The runtime's disk wasn't found.")?;
        if crate::host::disk_space(&self.vm_dir).is_some_and(|(free, _)| free < before / 2) {   // it ends up far smaller than this
            return Err("Not enough free space to compact the runtime.".into());
        }
        let _ = fs::remove_file(&temp);
        let write = || -> Result<(), String> {
            let from = Disk::open(&disk, "qcow2", false)?;
            image::pack(&from, &temp).map_err(|e| e.to_string())?;
            let to = Disk::open(&temp, "qcow2", true)?;
            to.check().map_err(|e| e.to_string())?;
            // The old file is deleted: the new one has to hold all of it.
            if image::same(&from, &to).map_err(|e| e.to_string())? { Ok(()) } else { Err("the new image differs".into()) }
        };
        if let Err(why) = write() {
            let _ = fs::remove_file(&temp);
            self.note(Level::Warn, "runtime", &format!("the disk wasn't compacted: {why}"));
            return Err("The runtime's disk couldn't be compacted.".into());
        }
        let _ = fs::remove_file(&old);
        if fs::rename(&disk, &old).is_err() {
            let _ = fs::remove_file(&temp);
            return Err("The runtime's disk is in use.".into());
        }
        if fs::rename(&temp, &disk).is_err() {
            let _ = fs::rename(&old, &disk);
            return Err("The compacted disk couldn't be put in place.".into());
        }
        let _ = fs::remove_file(&old);
        Ok((before, size(&disk).unwrap_or(0)))
    }

    pub fn shutdown(&self) -> Result<(), String> {
        let _one = self.lock();
        if self.pid() == 0 { return Ok(()); }
        let _stopping = self.mark_stopping();
        let _ = self.qmp().execute(r#"{"execute":"cont"}"#, REPLY);   // a paused macOS can't hear the power button
        launch::stop(&self.root, VM, false).map_err(|_| "The runtime didn't shut down cleanly.".into())
    }

    /// The end of the current run's log.
    pub fn qemu_log(&self, bytes: u64) -> String {
        ["logs\\qemu.log", "qemu.log"].iter().find_map(|name| {
            let mut file = fs::File::open(self.vm_dir.join(name)).ok()?;
            let length = file.metadata().ok()?.len();
            file.seek(SeekFrom::Start(length.saturating_sub(bytes))).ok()?;
            let mut text = Vec::new();
            file.read_to_end(&mut text).ok()?;
            Some(String::from_utf8_lossy(&text).into_owned())
        }).unwrap_or_default()
    }

    /// The newest GPU fault of this run. From the whole log (100-250 KB): after a loss the GPU library
    /// keeps logging, which pushed the loss out of a 64 KB tail, and it was never acted on.
    pub fn gpu_fault(&self) -> Option<Fault> { graphics::fault_in_log(&self.qemu_log(8 << 20)) }

    pub fn metal_driver(&self) -> Option<graphics::Driver> { graphics::driver_in_log(&self.qemu_log(8 << 20)) }
    pub fn root(&self) -> &Path { &self.root }

    pub fn graphics(&self) -> String { graphics::mode(&self.toml()).into() }

    /// Remembers that RWSM chose the compatible graphics by itself, and why.
    pub fn record_fallback(&self, fault: Fault) {
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
        let _ = fs::write(paths::config(&self.root, "graphics-fallback.json"), format!("{{\"reason\":\"{}\",\"time\":{time}}}\n", fault.name()));
        self.note(Level::Warn, "graphics", &format!("graphics: switched to compatible graphics ({})", fault.name()));
    }

    /// Stops a running runtime; it starts again with the next app. `ask_macos` shuts macOS down over SSH
    /// first: the power button alone can wait on an unsaved document's question until the engine is ended by force.
    pub fn set_graphics(&self, mode: &str, ask_macos: &dyn Fn()) -> Result<(), String> {
        if ![GPU, COMPATIBLE].contains(&mode) { return Err("Unknown graphics mode.".into()); }
        self.changeable()?;
        if self.is_macos27() { return Err(HAS_27.into()); }
        let forget = |name| { let _ = fs::remove_file(paths::config(&self.root, name)); };
        if self.graphics() == mode {
            if mode == GPU { forget("graphics-fallback.json"); }
            return Ok(());
        }
        let _one = self.lock();
        if self.pid() != 0 {
            let _stopping = self.mark_stopping();
            let _ = self.qmp().execute(r#"{"execute":"cont"}"#, REPLY);
            ask_macos();
            if launch::stop(&self.root, VM, false).is_err() { let _ = launch::stop(&self.root, VM, true); }
        }
        self.use_graphics(mode).map_err(|_| "RWSM couldn't change the graphics.")?;
        if mode != GPU { return Ok(()); }
        forget("graphics-fallback.json");
        forget("gpu-lost");
        Ok(())
    }

    /// It starts the macOS 27 that an older RWSM built.
    pub fn is_macos27(&self) -> bool {
        if opencore::starts_26(&self.vm_dir) { return false; }   // the user went back to 26
        if self.vm_dir.join(opencore::RECOVERY).exists() {
            // A build that hasn't switched to 27 yet, or stopped before it did: 26 is what runs.
            return paths::saved(&self.root, BUILD_27)["step"].as_str().is_none_or(|step| ["activate", "firstboot", "finish"].contains(&step));
        }
        paths::saved(&self.root, "macos27.json")["macos27"] == true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_the_screens_rate() {
        assert_eq!([(179, 180.05), (59, 59.94), (60, 60.0), (143, 180.05), (144, f64::NAN), (1, 180.0)].map(|(mode, exact)| whole_rate(mode, exact)), [180, 60, 60, 143, 144, 60]);
        assert!(screen_rate() >= 24);
        assert_eq!(["1920x1080", "3440x1440", "3840x2160", ""].map(wants_app_desktop), [true, true, false, false]);
    }

    #[test]
    fn reads_the_vms_settings() {
        let root = &std::env::temp_dir().join(format!("rwsm-runtime-{}", std::process::id()));
        let _ = fs::remove_dir_all(root);
        let runtime = Runtime::new(root);
        assert_eq!(runtime.status().state, State::NotInstalled);
        assert_eq!(runtime.ensure_running(), Err(NOT_INSTALLED.into()));
        let (first, second) = (runtime.mark_stopping(), runtime.mark_stopping());   // the window and the tray at once
        drop(first);
        assert!(runtime.stopping());
        drop(second);
        assert!(!runtime.stopping());
        fs::create_dir_all(runtime.vm_dir().join("logs")).unwrap();
        fs::create_dir_all(paths::config(root, "")).unwrap();
        let put = |name: &str, text: &str| fs::write(runtime.vm_dir().join(name), text).unwrap();
        put("vm.toml", "");
        assert_eq!((runtime.resources(), runtime.resolution().as_str(), runtime.follows_windows_screen()), ((4, 5120), "1920x1080", true));
        put("vm.toml", "cpus = 6\nmemory_mib = 8192 # MiB\n[display]\r\nresolution = \"2560x1440\"\r\n");
        put("rwsm-display-mode", "override\r\n");
        assert_eq!((runtime.resources(), runtime.resolution().as_str(), runtime.follows_windows_screen()), ((6, 8192), "2560x1440", false));
        put("qemu.pid", &std::process::id().to_string());   // another program's
        assert_eq!((runtime.pid(), runtime.status().state), (0, State::Off));

        put("logs\\qemu.log", &format!("{}G\n{}", graphics::OWN_LOST, "statistics\n".repeat(20_000)));
        assert_eq!(runtime.gpu_fault(), Some(Fault::DeviceLost));
        assert_eq!(runtime.qemu_log(11), "statistics\n");

        assert!(!runtime.is_macos27());
        fs::write(paths::config(root, "macos27.json"), "{\"macos27\":true}\n").unwrap();
        assert!(runtime.is_macos27());
        put(opencore::RECOVERY, "");
        fs::write(paths::config(root, BUILD_27), "{\"step\":\"laydown\",\"state\":\"failed\"}").unwrap();
        assert!(!runtime.is_macos27());
        fs::write(paths::config(root, BUILD_27), "{\"step\":\"finish\",\"state\":\"done\"}").unwrap();
        assert!(runtime.is_macos27());
        assert_eq!(runtime.set_graphics(COMPATIBLE, &|| ()), Err(HAS_27.into()));
        assert_eq!(runtime.ensure_running(), Err(HAS_27.into()));
        fs::write(paths::config(root, "setup-running"), "").unwrap();
        assert_eq!(runtime.ensure_running(), Err(SETTING_UP.into()));
        fs::remove_dir_all(root).unwrap();
    }
}
