//! The one owner of the macOS runtime: every start and stop goes through reims-ctl, so there is one
//! definition of it (vm.toml) and one QEMU command line.
//!
//! A snapshot of its memory isn't possible (the GPU device's state lives in the PC's GPU), so RWSM keeps
//! the runtime warm: running while an app is open, paused (no CPU used, resumes at once) when none is, and
//! shut down after a longer idle time, which frees its memory. The next app then boots macOS.
use crate::graphics::{self, Action, Fault, COMPATIBLE, GPU};
use crate::log::{self, Level};
use crate::win::Handle;
use crate::{child, macos27, opencore, paths, qemu, qmp, reims, ssh};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::Threading::*;

pub const VM: &str = "rwsm-default";
const WORK_DISK: &str = "rwsm27-work.qcow2";
const NOT_INSTALLED: &str = "The macOS runtime isn't installed.";
const SETTING_UP: &str = "macOS is still being set up.";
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

/// `private_mb` is QEMU's own memory (macOS's is mapped apart): what a leak grows.
pub struct Status { pub state: State, pub pid: u32, pub working_set_mb: u64, pub private_mb: u64 }

pub struct Runtime { root: PathBuf, vm_dir: PathBuf, one: Mutex<()> }

/// The size of Windows' main screen in pixels.
pub fn screen_size() -> (u32, u32) {
    unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode);
        (mode.dmPelsWidth, mode.dmPelsHeight)
    }
}

/// This PC's screen, "<width>x<height>", when macOS can have that size.
fn windows_screen() -> Option<String> {
    let (w, h) = screen_size();
    ((1024..=7680).contains(&w) && (720..=4320).contains(&h) && w * h <= 33_554_432).then(|| format!("{w}x{h}"))
}

impl Runtime {
    pub fn new(root: &Path) -> Runtime { Runtime { root: root.into(), vm_dir: reims::vm_dir(root, VM), one: Mutex::new(()) } }

    pub fn vm_dir(&self) -> &Path { &self.vm_dir }
    pub fn installed(&self) -> bool { self.vm_dir.join("vm.toml").exists() }
    pub fn qmp(&self) -> qmp::Client { qmp::Client::new(self.vm_dir.join("qmp.sock")) }
    pub fn toml(&self) -> String { opencore::vm_toml(&self.vm_dir) }

    fn lock(&self) -> MutexGuard<'_, ()> { self.one.lock().unwrap_or_else(|e| e.into_inner()) }
    fn reims(&self, args: &[&str]) -> Result<String, String> { reims::run(&self.root, args) }
    fn note(&self, level: Level, area: &str, text: &str) { log::both(&self.root, "runtime.log", level, area, text); }

    /// QEMU's process id, 0 when it isn't running.
    pub fn pid(&self) -> u32 {
        fs::read_to_string(self.vm_dir.join("qemu.pid")).ok().and_then(|p| p.trim().parse().ok())
            .filter(|&pid| qemu::process_runs(pid, &reims::qemu_tool(&self.root, "qemu-system-x86_64.exe"))).unwrap_or(0)
    }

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
        // Two QEMUs on one disk would end macOS's.
        if paths::setup_running(&self.root) { return Err(SETTING_UP.into()); }
        match state {
            State::Running | State::Starting => return Ok(()),
            State::Paused => {
                self.resume()?;
                sleep(Duration::from_millis(250));
                if self.status().state != State::Paused { return Ok(()); }
                if !self.qemu_log(8192).contains("WHPX: Unexpected VP exit code 4") {
                    return Err("The macOS runtime remains paused. Save a diagnostic report in Settings.".into());
                }
                let _one = self.lock();
                return self.reims(&["stop", VM, "--force"]).and_then(|_| self.reims(&["start", VM])).map(drop)
                    .map_err(|_| "The stopped macOS runtime couldn't be restarted.".into());
            }
            _ => {}
        }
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
        self.apply_profile();
        self.ensure_free_ssh_port();
        let Err(out) = self.reims(&["start", VM]) else { return Ok(()) };
        // A GPU below reims-vgpu's floor makes QEMU exit at once (Intel Iris Xe).
        let fault = graphics::fault_in_log(&(out + &self.qemu_log(64 << 10)));
        let on27 = self.is_macos27();
        if fault == Some(Fault::BelowFloor) && self.graphics() == GPU && graphics::action(Fault::BelowFloor, 0, on27) == Action::UseCompatible
            && self.reims(&["set", VM, "--graphics", COMPATIBLE]).is_ok() {
            self.record_fallback(Fault::BelowFloor);
            if self.reims(&["start", VM]).is_ok() { return Ok(()); }
        }
        Err(if fault == Some(Fault::BelowFloor) && on27 {
            "This PC's graphics can't run macOS 27, which needs GPU acceleration (the GPU lacks Vulkan features RWSM's runtime needs)."
        } else {
            "The macOS runtime didn't start."
        }.into())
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
        self.reims(&["set", VM, "--cpus", &cpus.to_string(), "--memory", &format!("{memory_mib}M")]).map(drop)
            .map_err(|_| "RWSM couldn't save the runtime's resources.".into())
    }

    /// The Mac's screen, "<width>x<height>". macOS draws a sharp HiDPI desktop on its own from 3840 pixels wide.
    pub fn resolution(&self) -> String { graphics::toml_text(&self.toml(), "display", "resolution").unwrap_or("1920x1080").into() }

    /// It takes the size of Windows' screen at every start; so do runtimes from before this was a choice.
    pub fn follows_windows_screen(&self) -> bool {
        fs::read_to_string(self.vm_dir.join("rwsm-display-mode")).ok().is_none_or(|mode| mode.trim() != "override")
    }

    /// The display has no window, so the size also goes to reims-vgpu.
    fn save_resolution(&self, size: &str) -> Result<String, String> {
        self.reims(&["set", VM, "--resolution", size, "--env", &format!("REIMS_VGPU_HEADLESS_MODE={size}")])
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

    /// Only while the runtime is off: QEMU itself holds the port while it runs.
    fn ensure_free_ssh_port(&self) {
        if self.pid() != 0 { return; }
        let current = ssh::port(&self.root);
        if ssh::port_free(current) { return; }
        let Some(next) = ssh::free_port(current).filter(|&p| p != current) else { return };
        if self.reims(&["set", VM, "--ssh-port", &next.to_string()]).is_ok() {
            self.note(Level::Info, "runtime", &format!("SSH port {current} is used by another program; the runtime now uses {next}"));
        }
    }

    fn extra_args(&self) -> String {
        let mut args = qemu::runtime_args(&self.vm_dir);
        if self.has_work_disk() { args = format!("{args} {}", qemu::work_disk_args(&self.vm_dir.join(WORK_DISK))); }
        args
    }

    /// RWSM's settings for the VM, before each start. They are checked against vm.toml itself: setup
    /// replaces the extra arguments, so a marker file could claim options that are gone.
    fn apply_profile(&self) {
        let toml = self.toml();
        let ready = paths::config(&self.root, "runtime-ready.json").exists();
        // No window of macOS's own screen: setup leaves it on, and it showed the Apple logo at every boot.
        if ready && !toml.contains("REIMS_VGPU_WINDOW = \"0\"") { let _ = self.reims(&["set", VM, "--env", "REIMS_VGPU_WINDOW=0"]); }
        if !qemu::has_runtime_args(&toml, &self.vm_dir) || self.has_work_disk() != toml.contains(qemu::WORK_DISK_MARK) {
            let _ = self.reims(&["set", VM, "--extra-args", &self.extra_args()]);
        }
        // QEMU's log, warnings only: without it RWSM can't see the GPU being lost.
        if !graphics::logs_enabled(&toml) { let _ = self.reims(&["set", VM, "--logs", "true", "--log-level", "warn"]); }
        // The installed system's disk on virtio-blk instead of emulated SATA, slow under WHPX (boot 60 s ->
        // 47 s). Tried once: "2-trial" until macOS is seen up on it, "2-ahci" when it wasn't.
        if matches!(self.profile().as_str(), "" | "0" | "1") && ready && self.reims(&["set", VM, "--disk-controller", "virtio"]).is_ok() {
            self.set_profile("2-trial");
        }
    }

    fn profile(&self) -> String { fs::read_to_string(self.vm_dir.join("rwsm-profile")).unwrap_or_default().trim().into() }
    fn set_profile(&self, profile: &str) { let _ = fs::write(self.vm_dir.join("rwsm-profile"), format!("{profile}\n")); }

    /// macOS starts from virtio-blk for the first time: call confirm_disk once it is known whether it came up.
    pub fn disk_on_trial(&self) -> bool { self.profile() == "2-trial" }

    pub fn confirm_disk(&self, came_up: bool) {
        if came_up { self.set_profile("2"); return; }
        {
            let _one = self.lock();
            let _ = self.reims(&["stop", VM, "--force"]);
            let _ = self.reims(&["set", VM, "--disk-controller", "ahci"]);
            self.set_profile("2-ahci");
        }
        let _ = self.ensure_running();
    }

    pub fn has_work_disk(&self) -> bool { self.vm_dir.join(WORK_DISK).exists() }
    pub fn work_disk_size(&self) -> u64 { fs::metadata(self.vm_dir.join(WORK_DISK)).map_or(0, |m| m.len()) }

    fn qemu_img(&self, args: &[&str], files: &[&Path], timeout: Duration) -> bool {
        let mut c = Command::new(reims::qemu_tool(&self.root, "qemu-img.exe"));
        c.args(args).args(files).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        child::spawn_with(&mut c, BELOW_NORMAL_PRIORITY_CLASS).ok().and_then(|mut p| child::wait(&mut p, timeout)) == Some(0)
    }

    /// The macOS 27 build's temporary second disk: made empty and attached, or detached and deleted. The
    /// runtime must be off.
    pub fn set_work_disk(&self, attach: bool) -> Result<(), String> {
        let _one = self.lock();
        if self.pid() != 0 { return Err("macOS must be shut down first.".into()); }
        let disk = self.vm_dir.join(WORK_DISK);
        if attach && !disk.exists() {
            // Sparse: it only takes the space macOS writes to it (about 50 GB at the peak).
            let file = disk.to_string_lossy();
            if !self.qemu_img(&["create", "-f", "qcow2", "-o", "cluster_size=2M", &file, "120G"], &[], Duration::from_secs(120)) || !disk.exists() {
                let _ = fs::remove_file(&disk);
                return Err("RWSM couldn't create the work disk.".into());
            }
        }
        if !attach && disk.exists() { fs::remove_file(&disk).map_err(|_| "RWSM couldn't delete the work disk.")?; }
        self.reims(&["set", VM, "--extra-args", &self.extra_args()]).map(drop)
            .map_err(|_| format!("RWSM couldn't {} the work disk.", if attach { "attach" } else { "detach" }))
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
        // Flattens a backing chain, skips unused and zero clusters, compresses the rest.
        let done = self.qemu_img(&["convert", "-c", "-m", "8", "-W", "-O", "qcow2", "-o", "compression_type=zstd"], &[&disk, &temp], Duration::from_secs(3 * 3600))
            && self.qemu_img(&["check", "-q"], &[&temp], Duration::from_secs(1800));
        if !done {
            let _ = fs::remove_file(&temp);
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
        let _ = self.qmp().execute(r#"{"execute":"cont"}"#, REPLY);   // a paused macOS can't hear the power button
        self.reims(&["stop", VM]).map(drop).map_err(|_| "The runtime didn't shut down cleanly.".into())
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

    pub fn graphics(&self) -> String { graphics::mode(&self.toml()).into() }

    /// Remembers that RWSM chose the compatible graphics by itself, and why.
    pub fn record_fallback(&self, fault: Fault) {
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
        let _ = fs::write(paths::config(&self.root, "graphics-fallback.json"), format!("{{\"reason\":\"{}\",\"time\":{time}}}\n", fault.name()));
        self.note(Level::Warn, "graphics", &format!("graphics: switched to VMware SVGA ({})", fault.name()));
    }

    /// Stops a running runtime; it starts again with the next app. `ask_macos` shuts macOS down over SSH
    /// first: the power button alone can wait on an unsaved document's question until QEMU is ended by force.
    pub fn set_graphics(&self, mode: &str, ask_macos: &dyn Fn()) -> Result<(), String> {
        if ![GPU, COMPATIBLE].contains(&mode) { return Err("Unknown graphics mode.".into()); }
        self.changeable()?;
        if mode == COMPATIBLE && self.is_macos27() { return Err("macOS 27 only runs with GPU acceleration.".into()); }
        let forget = |name| { let _ = fs::remove_file(paths::config(&self.root, name)); };
        if self.graphics() == mode {
            if mode == GPU { forget("graphics-fallback.json"); }
            return Ok(());
        }
        let _one = self.lock();
        if self.pid() != 0 {
            let _ = self.qmp().execute(r#"{"execute":"cont"}"#, REPLY);
            ask_macos();
            if self.reims(&["stop", VM]).is_err() { let _ = self.reims(&["stop", VM, "--force"]); }
        }
        // reims-ctl makes the OpenCore image again for the other graphics' drivers.
        let out = self.reims(&["set", VM, "--graphics", mode]).map_err(|_| "RWSM couldn't change the graphics.")?;
        if mode != GPU { return Ok(()); }
        // When it can't, it only warns, and macOS then has no driver for its GPU (black windows).
        if out.contains("update-opencore") || out.contains("lacks reims-vgpu") {
            if let Err(again) = self.reims(&["update-opencore", VM]) {
                self.note(Level::Error, "runtime", &format!("update-opencore failed:\n{out}{again}"));
                return Err("GPU acceleration is set, but RWSM couldn't add macOS's GPU drivers. Save a diagnostic report in Help.".into());
            }
        }
        forget("graphics-fallback.json");
        forget("gpu-lost");
        Ok(())
    }

    /// Makes it start macOS 26 or 27. macOS must be shut down.
    pub fn switch_macos(&self, to26: bool) -> Result<(), String> {
        let _one = self.lock();
        if self.pid() != 0 { return Err("macOS must be shut down first.".into()); }
        opencore::switch(&self.vm_dir, to26)
    }

    pub fn starts_26(&self) -> bool { opencore::starts_26(&self.vm_dir) }

    /// It starts macOS 27, which only draws with the GPU.
    pub fn is_macos27(&self) -> bool {
        if self.starts_26() { return false; }   // the user went back to 26
        if self.vm_dir.join(opencore::RECOVERY).exists() {
            // A build that hasn't switched to 27 yet, or stopped before it did: 26 is what runs.
            return macos27::switched_over(&paths::saved(&self.root, macos27::BUILD_STATE));
        }
        paths::saved(&self.root, "macos27.json")["macos27"] == true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_vms_settings() {
        let root = &std::env::temp_dir().join(format!("rwsm-runtime-{}", std::process::id()));
        let _ = fs::remove_dir_all(root);
        let runtime = Runtime::new(root);
        assert_eq!(runtime.status().state, State::NotInstalled);
        assert_eq!(runtime.ensure_running(), Err(NOT_INSTALLED.into()));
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

        put("logs\\qemu.log", &format!("reims-vgpu: x (rt-device-lost)\n{}", "statistics\n".repeat(20_000)));
        assert_eq!(runtime.gpu_fault(), Some(Fault::DeviceLost));
        assert_eq!(runtime.qemu_log(11), "statistics\n");

        assert!(!runtime.is_macos27());
        fs::write(paths::config(root, "macos27.json"), "{\"macos27\":true}\n").unwrap();
        assert!(runtime.is_macos27());
        put(opencore::RECOVERY, "");
        fs::write(paths::config(root, macos27::BUILD_STATE), "{\"step\":\"laydown\",\"state\":\"failed\"}").unwrap();
        assert!(!runtime.is_macos27());
        fs::write(paths::config(root, macos27::BUILD_STATE), "{\"step\":\"finish\",\"state\":\"done\"}").unwrap();
        assert!(runtime.is_macos27());
        assert_eq!(runtime.set_graphics(COMPATIBLE, &|| ()), Err("macOS 27 only runs with GPU acceleration.".into()));
        fs::write(paths::config(root, "setup-running"), "").unwrap();
        assert_eq!(runtime.ensure_running(), Err(SETTING_UP.into()));
        fs::remove_dir_all(root).unwrap();
    }
}
