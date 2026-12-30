//! What the runtime's log says about the PC's GPU, and what to do about it.
//!
//! RWSM's VM engine draws macOS on the GPU through Vulkan (src/rwsm-gpu). These failures leave macOS without a picture, and none fixes itself:
//!   - device lost: the GPU driver reset the Vulkan device. Every app window stays black until macOS restarts.
//!   - below the floor: the GPU lacks something that macOS needs. The engine ends at start.
//!   - driver crash: the GPU driver itself faults, and the engine ends with it.
//!
//! Compatible graphics draw without the GPU: slower, but every app shows. RWSM switches to them by itself after
//! a refusal at start or a second loss, and Settings > Graphics switches back.

use crate::vm::config::Toml;

/// As vm.toml has said since the first version.
pub const GPU: &str = "reims-vgpu";
pub const COMPATIBLE: &str = "vmware-svga";

/// What RWSM's engine writes to the log. rwsm-vm uses these texts, so the two can't differ.
pub const OWN_NO_VULKAN: &str = "the GPU can't be used: this PC has no Vulkan driver";
pub const OWN_TOO_OLD: &str = "the GPU can't be used: no GPU in this PC can do what macOS needs";
/// rwsm-gpu writes it.
pub const OWN_LOST: &str = "gpu: the GPU was lost: ";
pub const OWN_CRASH: &str = "the GPU's driver crashed: ";
/// What RWSM's kernel extension found in macOS.
pub const OWN_DRIVER_KNOWN: &str = "gpu: macOS's Metal driver is one that RWSM knows";
pub const OWN_DRIVER_UNKNOWN: &str = "gpu: macOS's Metal driver isn't one that RWSM knows";
pub const OWN_KERNEL_UNKNOWN: &str = "gpu: macOS's kernel isn't one that RWSM knows";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault { DeviceLost, BelowFloor, NoVulkan, DriverCrash, UnknownDriver }

impl Fault {
    pub fn name(self) -> &'static str {
        match self {
            Fault::DeviceLost => "device-lost",
            Fault::BelowFloor => "below-floor",
            Fault::NoVulkan => "no-vulkan",
            Fault::DriverCrash => "driver-crash",
            Fault::UnknownDriver => "unknown-driver",
        }
    }
}

/// What RWSM's kernel extension found: Apple's Metal driver in a version it has an entry for or not, or a kernel it can't work in.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Driver { Known, Unknown, OtherKernel }

pub fn driver_in_log(log: &str) -> Option<Driver> {
    [(OWN_DRIVER_KNOWN, Driver::Known), (OWN_DRIVER_UNKNOWN, Driver::Unknown), (OWN_KERNEL_UNKNOWN, Driver::OtherKernel)].into_iter()
        .filter_map(|(text, driver)| Some((log.rfind(text)?, driver))).max_by_key(|&(at, _)| at).map(|(_, driver)| driver)
}

/// The newest fault in the engine's log, which starts over at every start.
pub fn fault_in_log(log: &str) -> Option<Fault> {
    let last = |mark: &str| log.rfind(mark);
    [
        (last(OWN_NO_VULKAN), Fault::NoVulkan), (last(OWN_TOO_OLD), Fault::BelowFloor), (last(OWN_CRASH), Fault::DriverCrash), (last(OWN_LOST), Fault::DeviceLost),
    ].into_iter().filter_map(|(at, fault)| Some((at?, fault))).max_by_key(|&(at, _)| at).map(|(_, fault)| fault)
}

/// `key = value` in one of vm.toml's tables; "" is what stands before the first.
pub fn toml_value<'a>(toml: &'a str, table: &str, key: &str) -> Option<&'a str> {
    let mut current = "";
    toml.lines().map(str::trim).find_map(|line| {
        if let Some(name) = line.strip_prefix('[') { current = name.split(']').next()?; return None; }
        if current != table { return None; }
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim())
    })
}

/// The text of `key = "text"` in one of vm.toml's tables.
pub fn toml_text<'a>(toml: &'a str, table: &str, key: &str) -> Option<&'a str> { toml_value(toml, table, key)?.strip_prefix('"')?.split('"').next() }

/// The graphics vm.toml names.
pub fn mode(toml: &str) -> &str { toml_text(toml, "", "graphics").unwrap_or(GPU) }

/// The same from a vm.toml that was read already.
pub fn mode_of(toml: &Toml) -> &str { toml.text("", "graphics").unwrap_or(GPU) }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action { RestartOnGpu, UseCompatible }

/// `losses` counts device losses since GPU graphics were last chosen.
pub fn action(fault: Fault, losses: u32) -> Action {
    use {Action::*, Fault::*};
    match fault {
        DeviceLost | DriverCrash if losses <= 1 => RestartOnGpu,
        _ => UseCompatible,
    }
}

/// Counts a loss in the text of runtime\config\gpu-lost, "losses time pid": the losses, and the text to
/// save when this one is new. The log keeps a loss until the engine restarts, so one already counted for
/// the same process isn't.
pub fn count_loss(saved: &str, now: i64, pid: u32) -> (u32, Option<String>) {
    let mut words = saved.split_whitespace();
    let losses: u32 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    let time: i64 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    let last_pid: u32 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    if pid != 0 && pid == last_pid && losses > 0 { return (losses, None); }
    let losses = if now - time > 24 * 3600 { 1 } else { losses + 1 };
    (losses, Some(format!("{losses} {now} {pid}\n")))
}

/// Whether the engine's own memory (macOS's is mapped apart; ~2.7 GB is normal with GPU acceleration) is a
/// leak that has to end macOS before Windows runs out and ends the engine mid-write.
pub fn memory_runaway(private_mb: u64, host_mb: u64) -> bool { private_mb > (host_mb * 45 / 100).max(8192) }

/// For a GPU that lost its device: integrated ones with little memory of their own lose it under
/// macOS's compositor, and more of it, set in the BIOS, stops that.
pub fn memory_hint(vendor_id: u32, vram: u64) -> Option<String> {
    let mb = vram >> 20;
    if mb == 0 || mb >= 2048 { return None; }
    match vendor_id {
        0x1002 => Some(format!("This AMD graphics has {mb} MB of memory of its own. In the BIOS, set \"UMA Frame Buffer Size\" (AMD CBS > NBIO Common Options > GFX Configuration, or Advanced > Graphics) to 2G or 4G, then turn GPU acceleration back on.")),
        0x8086 => Some(format!("This Intel graphics has {mb} MB of memory of its own. If the BIOS offers \"DVMT Pre-Allocated\" or \"iGPU Memory\", raise it, then turn GPU acceleration back on.")),
        _ => None,
    }
}

/// The GPU needs Vulkan 1.3; older drivers (Intel UHD 615, Vulkan 1.1) are refused at the first start.
pub fn below_floor(vulkan: Option<(u32, u32, u32)>) -> bool { vulkan.is_some_and(|(major, minor, _)| (major, minor) < (1, 3)) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_extension_found() {
        assert_eq!((driver_in_log("x"), driver_in_log(&format!("{OWN_DRIVER_UNKNOWN}\n{OWN_DRIVER_KNOWN}\nx"))), (None, Some(Driver::Known)));
        assert_eq!(driver_in_log(OWN_KERNEL_UNKNOWN), Some(Driver::OtherKernel));
    }

    #[test]
    fn reads_the_log() {
        for (log, fault) in [
            (&format!("  0.1 {OWN_NO_VULKAN}\n"), Some(Fault::NoVulkan)), (&format!("  0.1 {OWN_TOO_OLD}\n"), Some(Fault::BelowFloor)),
            (&format!("  9.1 {OWN_LOST}G\n"), Some(Fault::DeviceLost)), (&format!("  9.1 {OWN_CRASH}igvk64.dll\n"), Some(Fault::DriverCrash)), (&OWN_DRIVER_UNKNOWN.to_string(), None), (&String::new(), None),
            (&format!("{OWN_TOO_OLD}\n{OWN_LOST}G\n"), Some(Fault::DeviceLost)), (&format!("{OWN_LOST}G\n{OWN_TOO_OLD}\n"), Some(Fault::BelowFloor)),   // the newest wins
        ] {
            assert_eq!(fault_in_log(log), fault, "{log}");
        }
    }

    #[test]
    fn decides_what_to_do() {
        use {Action::*, Fault::*};
        for (fault, losses, want) in [(DriverCrash, 1, RestartOnGpu), (DriverCrash, 2, UseCompatible), (DeviceLost, 1, RestartOnGpu), (DeviceLost, 2, UseCompatible),
            (BelowFloor, 0, UseCompatible), (NoVulkan, 0, UseCompatible), (UnknownDriver, 0, UseCompatible)] { assert_eq!(action(fault, losses), want); }
        // Counted again every 15 s, a macOS slow to shut down was ended by force.
        assert_eq!(count_loss("", 1000, 41), (1, Some("1 1000 41\n".into())));
        assert_eq!(count_loss("1 1000 41\n", 1105, 41), (1, None));
        assert_eq!(count_loss("1 1000 41\n", 1300, 42), (2, Some("2 1300 42\n".into())));
        assert_eq!(count_loss("2 1300 42\n", 1300 + 25 * 3600, 43).0, 1);   // a day later
        assert_eq!(count_loss("1 1000\n", 1100, 42).0, 2);   // as an older version wrote it
        assert!(count_loss("1 1000\n", 1100, 0).1.is_some());
        assert!(!memory_runaway(2715, 16384) && memory_runaway(44000, 16384) && !memory_runaway(20000, 65536) && memory_runaway(30000, 65536));
        assert!(below_floor(Some((1, 1, 0))) && below_floor(Some((1, 2, 9))) && !below_floor(Some((1, 3, 0))) && !below_floor(Some((1, 4, 0))) && !below_floor(None));
        assert!(memory_hint(0x1002, 512 << 20).is_some_and(|h| h.contains("UMA Frame Buffer Size") && h.contains("512 MB")));
        assert!(memory_hint(0x8086, 128 << 20).is_some_and(|h| h.contains("DVMT")));
        for (vendor, vram) in [(0x1002, 4096 << 20), (0x10de, 512 << 20), (0x1002, 0)] { assert_eq!(memory_hint(vendor, vram), None); }
    }

    #[test]
    fn reads_vm_toml() {
        let toml = "name = \"rwsm-default\"\r\ncpus = 4\r\nextra_args = [\r\n    \"-vnc\",\r\n]\r\ngraphics = \"reims-vgpu\"\r\n\r\n[display]\r\nresolution = \"1920x1080\"\r\n\r\n[logs]\r\nenabled = false\r\nlevel = \"info\"\r\n\r\n[q35]\r\ngraphics = \"not-this-one\"\r\n";
        assert_eq!((mode(toml), toml_text(toml, "display", "resolution")), (GPU, Some("1920x1080")));
        assert_eq!(mode("graphics = \"vmware-svga\"\n"), COMPATIBLE);
        assert_eq!(mode("graphics_extra = \"x\"\n"), GPU);
        assert_eq!(mode("[q35]\ngraphics = \"vmware-svga\"\n"), GPU);   // only the top level
    }
}
