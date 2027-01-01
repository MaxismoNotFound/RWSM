//! RWSM's own engine: runs the Mac that a folder with vm.toml describes, on Windows' hypervisor.
//!   rwsm-vm <folder>
mod acpi;
mod block;
mod bus;
mod chipset;
mod clock;
mod control;
mod cpu;
mod crash;
mod firmware;
mod gpu;
mod hv;
mod mem;
mod net;
mod passed;
mod pci;
mod screen;
mod sound;
mod stats;
mod stick;
mod task;
mod usb;
mod virtio;

use hv::{End, Machine};
use rwsm_runtime::{graphics, qemu, vm::{config::Toml, frames::Frames, image::Disk, launch}};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Writes a line to the log, with the time of day and the time since the start.
#[macro_export]
macro_rules! note { ($($t:tt)*) => { $crate::log(format_args!($($t)*)) } }

pub fn log(text: std::fmt::Arguments) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    eprintln!("{} {:>9.3} {text}", rwsm_runtime::log::timestamp(), START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64());
}

/// What vm.toml says.
struct Settings { cpus: u32, memory_mib: u64, disk: (PathBuf, String), opencore: (PathBuf, String), installer: Option<PathBuf>, stick: Option<PathBuf>, audio: bool, code: PathBuf, variables: PathBuf, size: (u16, u16), desktop: Option<(u16, u16)>, /// Pictures a second.
    rate: u32, network: Option<([u8; 6], u16)>, /// Draw with the PC's GPU; if not, macOS draws into the plain screen itself.
    gpu: bool, folder: PathBuf, trial: Option<Trial> }

/// vm.toml's table [trial], for tests with a Mac that must stay as it is: its disk is only read, what macOS writes goes into a new changes.qcow2 beside vm.toml, and the first restart or panic ends the run. `gpu`: a part of the name of the GPU to use.
struct Trial { gpu: String }

impl Settings {
    fn installer_changes(&self) -> PathBuf { self.disk.0.with_file_name("installer-changes.qcow2") }

    fn read(folder: &Path) -> Result<Settings, String> {
        let t = Toml::read(folder)?;
        let need = |table: &str, key: &str| t.text(table, key).map(|p| folder.join(p)).ok_or_else(|| format!("vm.toml has no {key}"));
        let number = |key: &str| t.number("", key).ok_or_else(|| format!("vm.toml has no {key}"));
        let format = |table: &str, key: &str, usual: &str| t.text(table, key).unwrap_or(usual).to_string();
        let size = |key| t.text("display", key).and_then(|r| { let (w, h) = r.split_once('x')?; Some((w.parse().ok()?, h.parse().ok()?)) });
        let (size, desktop) = (size("resolution").unwrap_or((1920, 1080)), size("app_desktop"));
        let rate = t.number("display", "refresh_rate").map_or(60, |n| n.clamp(30, 500) as u32);
        let gpu = match graphics::mode_of(&t) { graphics::GPU => true, graphics::COMPATIBLE => false, other => return Err(format!("vm.toml names unknown graphics: {other}")) };
        let trial = launch::is_trial(&t).then(|| Trial { gpu: t.text("trial", "gpu").unwrap_or("").into() });
        let (cpus, memory_mib) = (number("cpus")? as u32, number("memory_mib")?);
        if !(1..=64).contains(&cpus) || !(1024..=1 << 20).contains(&memory_mib) { return Err("vm.toml has an impossible number of processors or amount of memory".into()); }
        let network = if t.flag("network", "enabled", true) {
            let mac: Option<Vec<u8>> = t.text("network", "mac").and_then(|m| m.split(':').map(|b| u8::from_str_radix(b, 16).ok()).collect());
            let port = t.number("network", "ssh_port").and_then(|p| u16::try_from(p).ok());
            Some((mac.and_then(|m| m.try_into().ok()).ok_or("vm.toml has no usable mac")?, port.ok_or("vm.toml has no ssh_port")?))
        } else { None };
        Ok(Settings { installer: t.text("q35", "installer").map(|p| folder.join(p)),
            stick: qemu::drive_option(&t.list("", "extra_args"), "rwsmpayload", "dir"), audio: t.flag("audio", "enabled", true), gpu, folder: folder.into(), trial, network, cpus, memory_mib, disk: (need("", "disk")?, format("", "disk_format", "qcow2")), opencore: (need("q35", "opencore")?, format("q35", "opencore_format", "raw")), code: need("q35", "firmware_code")?, variables: need("q35", "firmware_vars")?, desktop, size, rate })
    }
}

/// Hears from RWSM's kernel extension (rwsm-kext) whether it could give Apple's Metal driver what it lacks. The service finds the line in the log.
struct Told;
impl bus::Device for Told {
    fn read(&self, _: u8, _: u64, size: u8) -> u64 { u64::MAX >> (64 - 8 * size as u32) }
    fn write(&self, _: u8, _: u64, _: u8, value: u64) {
        note!("{}", match value { 1 => graphics::OWN_DRIVER_KNOWN, 2 => graphics::OWN_DRIVER_UNKNOWN, 3 => graphics::OWN_KERNEL_UNKNOWN, _ => return });
    }
}

/// The GPU's part in this file, made before the service hears from the engine: a PC whose GPU can't draw for macOS ends the start with the reason.
fn renderer(s: &Settings) -> Result<Option<rwsm_gpu::render::Renderer>, String> {
    if !s.gpu { note!("gpu: off, as vm.toml says"); return Ok(None); }
    gpu::renderer(s.trial.as_ref().map_or("", |t| &t.gpu), s.folder.join("gpu-shaders")).map(Some)
}

/// Finds macOS's last words in its memory. After a quotation mark they are those of an earlier panic, in a report that macOS has read.
fn find_panic(bytes: &[u8]) -> Option<String> {
    const START: &[u8] = b"panic(cpu ";
    let mut at = 0;
    while let Some(i) = bytes[at..].windows(START.len()).position(|w| w == START) {
        let from = at + i;
        at = from + START.len();
        if bytes.get(at).is_some_and(u8::is_ascii_digit) && (from == 0 || bytes[from - 1] != b'"') {
            let text = &bytes[from..(from + 7000).min(bytes.len())];
            return Some(String::from_utf8_lossy(text.split(|&b| b == 0).next().unwrap()).into());
        }
    }
    None
}

/// Puts them into the log and into a file, which the service looks for.
fn show_panic(ram: &mem::Ram, folder: &Path) {
    let Some(text) = ram.blocks().into_iter().find_map(|(_, base, size)| find_panic(unsafe { std::slice::from_raw_parts(base, size as usize) })) else { return note!("no panic in macOS's memory") };
    note!("{text}");
    // Under another name first, so that the service never reads half of it.
    let (file, new) = (folder.join(launch::PANIC), folder.join("logs\\macos-panic.new"));
    if let Err(why) = std::fs::write(&new, format!("{}\n{text}\n", rwsm_runtime::log::timestamp())).and_then(|_| std::fs::rename(&new, &file)) { note!("the panic can't be written to {}: {why}", file.display()); }
}

/// Runs the Mac once, from power on to power off or restart.
fn run(s: &Settings, renderer: Option<rwsm_gpu::render::Renderer>, ssh: Option<&TcpListener>, frames: &Arc<Frames>, current: &control::Current) -> Result<End, String> {
    let machine = Arc::new(Machine::new(s.cpus, s.memory_mib << 20)?);
    let m = &machine;
    let flash = firmware::load(m, &s.code, &s.variables)?;
    let io = chipset::IoApic::new(m);
    m.memory.add(chipset::IoApic::ADDRESS, 0x1000, io.clone(), 0);
    let finished = io.clone();
    let _ = m.on_eoi.set(Box::new(move |vector| finished.finished(vector)));
    m.memory.add(chipset::Hpet::ADDRESS, 0x400, chipset::Hpet::new(&io), 0);
    m.memory.add(0xfed1_c000, 0x4000, chipset::Scratch::new(0x4000), 0);   // the chipset's own registers
    let legacy = chipset::Legacy::new(m, &io, launch::SMC_KEY);

    let root = Arc::new(pci::Root::default());
    m.ports.add(0xcf8, 8, root.clone(), pci::PORTS);
    m.memory.add(pci::ECAM, 0x10_0000, root.clone(), pci::MEMORY);
    let intel = |device: u16, class: u32| pci::Function::new(m, pci::About { vendor: 0x8086, device, subsystem: (0x1af4, 0x1100), class, revision: 2 }, [None; 6], None, None, &[]);
    root.add(0, 0, intel(0x29c0, 0x060000).with(0x40, &[0; 0xc0], &[0xff; 0xc0]));
    root.add(0x1f, 0, intel(0x2918, 0x060100).with(0x40, &[0; 0xc0], &[0xff; 0xc0]).with(0x0e, &[0x80], &[]));
    root.add(0x1f, 3, intel(0x2930, 0x0c0500));
    let screen = screen::Screen::new(s.size, s.desktop, s.rate, frames.clone());
    let display = screen.function(m);
    root.add(4, 0, display.clone());
    if let Some(renderer) = renderer {
        root.add(11, 0, gpu::Gpu::function(m, &screen, renderer, s.trial.as_ref().map(|_| s.folder.clone()))?);
        display.only_for_firmware();
        m.ports.add(0x5257, 1, Arc::new(Told), 0);
    }
    let (usb, controller) = usb::Usb::new(m);
    root.add(5, 0, controller);
    let mut blocks = Vec::new();
    let disk = match &s.trial { Some(_) => Disk::open(&s.disk.0, &s.disk.1, false)?.with_changes_in(&s.folder.join("changes.qcow2"))?, None => Disk::open(&s.disk.0, &s.disk.1, true)? };
    let mut disks = vec![(2, Disk::open(&s.opencore.0, &s.opencore.1, true)?, "opencore"), (6, disk, "disk")];
    if let Some(installer) = &s.installer {
        // macOS's installer writes to its own disk too. That lasts until the Mac is off, over its restarts.
        disks.push((9, Disk::open(installer, "raw", false)?.with_changes_in(&s.installer_changes())?, "installer"));
    }
    if let Some(folder) = &s.stick { usb.plug(stick::Stick::new(&usb, folder, "RWSMPAYLOAD")?); }
    for (slot, disk, name) in disks {
        let disk = Arc::new(disk);
        let (queues, msix) = virtio::Transport::new(m, 1);
        let block = block::Block::new(disk.clone(), queues[0].clone(), name);
        root.add(slot, 0, virtio::Transport::function(m, block.clone(), queues, msix));
        blocks.push((block, disk));
    }

    let mut net = None;
    if let (Some((mac, _)), Some(ssh)) = (s.network, ssh) {
        let (queues, msix) = virtio::Transport::new(m, 2);
        let n = net::Net::new(queues.clone(), mac, ssh.try_clone().map_err(|e| e.to_string())?)?;
        root.add(3, 0, virtio::Transport::function(m, n.clone(), queues, msix));
        net = Some(n);
    }

    let mut sounds = Vec::new();
    if s.audio {
        for (slot, input) in [(7, false), (8, true)] {
            let (queues, msix) = virtio::Transport::new(m, 4);
            let sound = sound::Sound::new(queues.clone(), input)?;
            root.add(slot, 0, virtio::Transport::function(m, sound.clone(), queues, msix));
            sounds.push(sound);
        }
    }

    let mut files = vec![("etc/e820", firmware::memory_map(m)), ("etc/system-states", vec![128, 0, 0, 0, 0, 128]), ("bootorder", b"/pci@i0cf8/scsi@2/disk@0,0\n\0".to_vec())];
    files.extend(acpi::files(s.cpus, m.ram.low(), &[0, 2 << 3, 3 << 3, 4 << 3, 5 << 3, 6 << 3, 7 << 3, 8 << 3, 9 << 3, 10 << 3, 11 << 3, 0x1f << 3, 0x1f << 3 | 3]));
    files.extend(acpi::parts(s.cpus, s.memory_mib, &launch::processor()));
    let _files = firmware::Files::new(m, files);

    let threads: Vec<_> = (0..s.cpus).map(|i| { let m = m.clone(); std::thread::spawn(move || m.run(i)) }).collect();
    let watcher = screen.watch(m, display);
    *current.lock().unwrap() = Some(control::Parts { machine: machine.clone(), usb, screen: screen.clone(), legacy, disks: blocks.iter().map(|b| b.1.clone()).collect() });
    let end = loop {
        let end = m.stop.wait(std::time::Duration::from_secs(2));
        for f in &flash { f.save(); }   // so that little is lost if this program is ended
        if let Some(end) = end { break end; }
    };
    *current.lock().unwrap() = None;
    // Again and again, as a processor may just be on its way into the VM.
    while threads.iter().any(|t| !t.is_finished()) { m.cancel_all(); std::thread::sleep(std::time::Duration::from_millis(5)); }
    screen.wake();
    let _ = watcher.join();
    for s in &sounds { s.end(); }
    if let Some(n) = net { n.end(); }
    for (block, disk) in &blocks { block.end(); disk.close().map_err(|e| format!("the disk can't be written: {e}"))?; }
    for f in &flash { f.save(); }
    stats::show();
    if end == End::Reset { show_panic(&m.ram, &s.folder); if s.trial.is_some() { return Ok(End::Off); } }
    // The devices and the machine hold each other.
    m.ports.clear();
    m.memory.clear();
    root.clear();
    Ok(end)
}

fn main() {
    let Some(folder) = std::env::args_os().nth(1).map(PathBuf::from) else { eprintln!("rwsm-vm <folder with vm.toml>"); std::process::exit(2) };
    crash::watch();
    let end = Settings::read(&folder).and_then(|s| {
        if s.trial.is_some() {
            // Nothing of the Mac's own is written: these three are, so they have to be the trial's copies.
            for file in [&s.variables, &s.opencore.0] { if file.parent() != Some(&s.folder) { return Err(format!("a trial would write to {}", file.display())); } }
            let _ = std::fs::remove_file(s.folder.join("changes.qcow2"));
        }
        let mut gpu = renderer(&s)?;
        let ssh = s.network.map(|(_, port)| TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("port {port} can't be used: {e}"))).transpose()?;
        let current = control::Current::default();
        control::listen(&folder, &current)?;
        let frames = Arc::new(Frames::new(std::process::id()).ok_or("Windows has no memory left for the screen")?);
        let _ = std::fs::write(folder.join("qemu.pid"), std::process::id().to_string());
        let _ = std::fs::remove_file(s.installer_changes());
        let end = loop { match run(&s, gpu.take(), ssh.as_ref(), &frames, &current) { Ok(End::Reset) => { note!("the Mac restarts"); gpu = match renderer(&s) { Ok(g) => g, Err(why) => break Err(why) }; } end => break end } };
        let _ = std::fs::remove_file(s.installer_changes());
        for name in control::SOCKETS.into_iter().chain(["qemu.pid"]) { let _ = std::fs::remove_file(folder.join(name)); }
        end
    });
    match end {
        Ok(end) => { note!("the Mac ended: {end:?}"); std::process::exit((end == End::Crash) as i32) }
        Err(why) => { note!("{why}"); std::process::exit(1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_a_new_panic() {
        let panic = "panic(cpu 2 caller 0xffffff800c067b1b): pmap_recycle_page: page 0x1000 is referenced @pmap.c:1511\nPanicked task";
        assert_eq!(find_panic(format!("panic(cpu %d caller\0{panic}\0more").as_bytes()).as_deref(), Some(panic));
        assert_eq!(find_panic(panic.as_bytes()).as_deref(), Some(panic));
        // Those in the kernel's code and in the report of an earlier panic.
        assert_eq!(find_panic(format!("panic(cpu %d caller\0{{\"macOSPanicString\":\"{panic}\"}} panic(cpu ").as_bytes()), None);
    }

    #[test]
    fn a_panic_goes_into_the_services_file() {
        let folder = std::env::temp_dir().join(format!("rwsm-panic-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("logs")).unwrap();
        let (ram, file) = (mem::Ram::new(4 << 20), folder.join(launch::PANIC));
        show_panic(&ram, &folder);
        assert!(!file.exists());   // an ordinary restart
        ram.write(0x12345, b"panic(cpu 2 caller 0x1): one\nPanicked task\0");
        show_panic(&ram, &folder);
        show_panic(&ram, &folder);   // and over an earlier one
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.lines().nth(1) == Some("panic(cpu 2 caller 0x1): one") && text.ends_with("Panicked task\n"), "{text}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
