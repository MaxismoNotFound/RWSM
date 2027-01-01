//! Starts and stops the VM engine.
use super::config::Toml;
use super::{bootimage, dir};
use crate::qmp::Client;
use crate::{child, log, qemu, win};
use crate::win::Handle;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::*;

/// Apple's SMC key, which macOS asks the machine for. It isn't in Git: build.rs reads it from a local file.
pub const SMC_KEY: &str = env!("RWSM_SMC_KEY");

/// The name of this PC's processor.
pub fn processor() -> String {
    use std::arch::x86_64::__cpuid;
    // Each of these is on every x86-64 processor since 2003.
    let brand: Vec<u8> = (0x8000_0002..=0x8000_0004).flat_map(|leaf| { let r = __cpuid(leaf); [r.eax, r.ebx, r.ecx, r.edx] }).flat_map(u32::to_le_bytes).collect();
    String::from_utf8_lossy(&brand).trim_matches(['\0', ' ']).into()
}

/// vm.toml belongs to a test that must leave the Mac's disk as it is: main.rs of rwsm-vm says how.
pub fn is_trial(toml: &Toml) -> bool { toml.has("trial") }

/// RWSM's VM engine, src/rwsm-vm.
pub fn engine() -> PathBuf { win::exe_dir().join("rwsm-vm.exe") }

/// In the VM's folder: macOS's last words after a kernel panic. The engine writes it, the service tells the user and takes it away.
pub const PANIC: &str = "logs\\macos-panic.txt";

/// The engine's process id, 0 when it isn't running. The names of its files are those of older runtimes.
pub fn pid(root: &Path, vm: &str) -> u32 {
    fs::read_to_string(dir(root, vm).join("qemu.pid")).ok().and_then(|p| p.trim().parse().ok()).filter(|&pid| qemu::process_runs(pid, &engine())).unwrap_or(0)
}

fn log_tail(vm_dir: &Path) -> String {
    let text = fs::read(vm_dir.join("logs\\qemu.log")).unwrap_or_default();
    String::from_utf8_lossy(&text[text.len().saturating_sub(16 << 10)..]).into_owned()
}

/// Starts the VM and waits until the engine has made its devices. Err: why it didn't, with what the engine said.
pub fn start(root: &Path, vm: &str) -> Result<(), String> {
    let done = start_locked(root, vm);
    log::append(root, "runtime.log", &match &done { Ok(()) => "the VM started".into(), Err(why) => format!("the VM didn't start: {why}") });
    if let Err(why) = &done { log::event(root, log::Level::Warn, "runtime", &format!("the VM didn't start: {}", log::last_text_line(why, 300))); }
    done
}

fn start_locked(root: &Path, vm: &str) -> Result<(), String> {
    let folder = dir(root, vm);
    // The service, setup and the command line can all start it, and two engines on one disk destroy it.
    let _one = fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(folder.join("vm.lock"))
        .map_err(|e| format!("another RWSM program is starting this VM ({e})"))?;
    if pid(root, vm) != 0 { return Err("the VM is already running".into()); }
    if SMC_KEY.is_empty() { return Err("this RWSM was built without Apple's SMC key (see build.rs), so it can't start macOS".into()); }
    let _ = fs::remove_file(folder.join("qemu.pid"));   // of an engine that crashed
    // On a full drive for example. macOS still starts with the drivers it had.
    if let Err(why) = bootimage::update_drivers(root, &folder, &Toml::read(&folder)?) { log::append(root, "runtime.log", &format!("macOS's graphics drivers weren't updated: {why}")); }
    let program = engine();

    log::keep_previous_run(root, &folder);
    let logs = folder.join("logs");
    let _ = fs::create_dir_all(&logs);
    let output = fs::File::create(logs.join("qemu.log")).map_err(|e| format!("the engine's log can't be written: {e}"))?;
    let _ = fs::remove_file(logs.join("serial.log"));
    let mut c = Command::new(&program);
    c.arg(&folder).current_dir(root).stdin(Stdio::null()).stdout(output.try_clone().map_err(|e| e.to_string())?).stderr(output);
    let mut engine = child::spawn(&mut c).map_err(|e| format!("{} couldn't be started: {e} (os error {})", program.display(), e.raw_os_error().unwrap_or(0)))?;
    drop(c);   // its copies of the log's handle

    let client = Client::new(folder.join("qmp.sock"));
    let since = Instant::now();
    loop {
        if let Ok(Some(code)) = engine.try_wait() { return Err(format!("the engine ended with {code}\n{}", log_tail(&folder))); }
        if client.status(Duration::from_secs(2)).is_some() { return Ok(()); }
        // It runs but doesn't answer: a slow PC, or a graphics driver that takes its time. Callers wait for macOS itself.
        if since.elapsed() > Duration::from_secs(60) { return Ok(()); }
        sleep(Duration::from_millis(100));
    }
}

/// Shuts macOS down and waits for the engine to end, or with `force` ends it at once. Err: macOS didn't shut
/// down in time and was powered off, or can't be asked (nothing is done then).
pub fn stop(root: &Path, vm: &str, force: bool) -> Result<(), String> {
    let done = stop_vm(root, vm, force);
    log::append(root, "runtime.log", &format!("the VM was stopped{}: {}", if force { " by force" } else { "" }, done.as_ref().err().map_or("done", |e| e)));
    done
}

fn stop_vm(root: &Path, vm: &str, force: bool) -> Result<(), String> {
    let folder = dir(root, vm);
    let id = pid(root, vm);
    if id == 0 { return Ok(()); }
    let Some(process) = Handle::new(unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, id) }) else { return Ok(()) };
    let ended = |wait: Duration| unsafe { WaitForSingleObject(process.0, wait.as_millis() as u32) == WAIT_OBJECT_0 };
    let client = Client::new(folder.join("qmp.sock"));
    let quit = || {
        // Its own command first: killed, the engine loses what the disk image's index still held in memory.
        let _ = client.execute(r#"{"execute":"quit"}"#, Duration::from_secs(10));
        if !ended(Duration::from_secs(30)) { unsafe { TerminateProcess(process.0, 1); } }
        if ended(Duration::from_secs(10)) { Ok(()) } else { Err("the engine doesn't end") }
    };
    if force { return quit().map_err(String::from); }
    let limit = Duration::from_secs(Toml::read(&folder)?.number("", "stop_timeout_secs").unwrap_or(90).clamp(10, 3600));
    // The keys that shut a Mac down without a question; its power button only asks.
    let pressed = client.combo(&["ctrl", "alt", "meta_l", "power"], Duration::from_millis(100));
    if ended(limit / 3) { return Ok(()); }
    let button = client.execute(r#"{"execute":"system_powerdown"}"#, Duration::from_secs(10)).is_ok();
    if !pressed && !button { return Err("the engine doesn't answer".into()); }
    if ended(limit - limit / 3) { return Ok(()); }
    quit()?;
    Err(format!("macOS didn't shut down within {} seconds and was powered off", limit.as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_although_the_boot_image_cannot_be_updated() {
        if SMC_KEY.is_empty() { return; }
        let root = &std::env::temp_dir().join(format!("rwsm-start-{}", std::process::id()));
        fs::create_dir_all(dir(root, "vm")).unwrap();
        fs::write(dir(root, "vm").join("vm.toml"), "graphics = \"reims-vgpu\"\n[q35]\nopencore = \"opencore.qcow2\"\n").unwrap();   // its image isn't there, and neither is the engine
        fs::write(dir(root, "vm").join("qemu.pid"), "1").unwrap();
        let why = start(root, "vm").unwrap_err();
        assert!(why.contains("rwsm-vm.exe couldn't be started"), "{why}");
        assert!(!dir(root, "vm").join("qemu.pid").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn describes_the_processor() { assert!(!processor().is_empty() && !processor().contains('\0')); }
}
