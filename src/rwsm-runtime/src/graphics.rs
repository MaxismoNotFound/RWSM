//! What the runtime's QEMU log says about the PC's GPU, and what to do about it.
//!
//! reims-vgpu draws macOS on the GPU through Vulkan. These failures leave macOS without a picture, and
//! none fixes itself:
//!   - device lost: the GPU driver reset the Vulkan device, mostly on AMD integrated GPUs with 512 MB
//!     of dedicated memory and some Radeon cards. Every app window stays black
//!     until QEMU restarts.
//!   - below the floor: the GPU lacks Vulkan features the runtime needs (Intel Iris Xe: shaderInt64),
//!     or the translator refuses it (GeForce GTX 1070). QEMU exits at start.
//!   - driver crash: the GPU driver itself faults (Intel UHD 630's igvk64.dll) and QEMU ends a few
//!     minutes after every start.
//!
//! VMware SVGA draws without the GPU: slower, but every app shows. RWSM switches to it by itself after
//! a refusal at start or a second loss, and Settings > Graphics switches back. macOS 27 is never
//! switched: it only draws with the GPU.

pub const GPU: &str = "reims-vgpu";
pub const COMPATIBLE: &str = "vmware-svga";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault { DeviceLost, BelowFloor, NoVulkan, DriverCrash }

impl Fault {
    pub fn name(self) -> &'static str {
        match self {
            Fault::DeviceLost => "device-lost",
            Fault::BelowFloor => "below-floor",
            Fault::NoVulkan => "no-vulkan",
            Fault::DriverCrash => "driver-crash",
        }
    }
}

/// The newest fault in a QEMU log, which starts over at every start.
pub fn fault_in_log(log: &str) -> Option<Fault> {
    let last = |marks: &[&str]| marks.iter().filter_map(|m| log.rfind(m)).max();
    // One line of several says that the exception ends QEMU.
    let crash = log.rmatch_indices("reims-vgpu: exception 0x").map(|(at, _)| at)
        .find(|&at| log[at..].lines().next().is_some_and(|line| line.contains("the process ends")));
    [
        (last(&["Unable to find a Vulkan driver", "vkCreateInstance failed"]), Fault::NoVulkan),
        (last(&["rt-refused-no-device", "below the runtime's floor", "MTLCreateSystemDefaultDevice: metal2vulkan-runtime refused it"]), Fault::BelowFloor),
        (crash, Fault::DriverCrash),
        (last(&["(rt-device-lost)", "rt's device is lost"]), Fault::DeviceLost),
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

/// Whether QEMU writes its log, without which a lost GPU can't be seen.
pub fn logs_enabled(toml: &str) -> bool { toml_value(toml, "logs", "enabled").is_some_and(|v| v.starts_with("true")) }

/// StopMacos: shut macOS down cleanly. Left running on a lost device, the GPU library's memory grew to
/// ~43 GB overnight until Windows ended QEMU mid-write, and the macOS disk was damaged beyond repair,
/// twice.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action { RestartOnGpu, UseCompatible, TellUser, StopMacos }

/// `losses` counts device losses since GPU graphics were last chosen.
pub fn action(fault: Fault, losses: u32, macos27: bool) -> Action {
    use {Action::*, Fault::*};
    match (fault, macos27) {
        (DeviceLost | DriverCrash, true) => if losses <= 3 { RestartOnGpu } else { StopMacos },
        (DeviceLost | DriverCrash, false) => if losses <= 1 { RestartOnGpu } else { UseCompatible },
        (BelowFloor, false) => UseCompatible,
        (NoVulkan, _) | (_, true) => TellUser,   // a driver to install, which the start error says
    }
}

/// Counts a loss in the text of runtime\config\gpu-lost, "losses time pid": the losses, and the text to
/// save when this one is new. QEMU's log keeps a loss until QEMU restarts, so one already counted for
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

/// Whether QEMU's own memory (macOS's is mapped apart; ~2.7 GB is normal with GPU acceleration) is a
/// leak that has to end macOS before Windows runs out and ends QEMU mid-write.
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

/// reims-vgpu needs Vulkan 1.3; older drivers (Intel UHD 615, Vulkan 1.1) are refused at the first start.
pub fn below_floor(vulkan: Option<(u32, u32, u32)>) -> bool { vulkan.is_some_and(|(major, minor, _)| (major, minor) < (1, 3)) }

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as reported on AMD, Intel Iris Xe and Intel UHD 630.
    const LOST: &str = "reims-vgpu: the rt platform's device on AMD Radeon(TM) Graphics (1002:164e) was lost at vkQueueSubmit2 (ERROR_DEVICE_LOST): every command buffer fails from here on, and nothing makes the device again (rt-device-lost)\nreims-vgpu WARN reims_vgpu_vulkan::rt_swapchain: rt's device is lost, which nothing makes again\n";
    const FLOOR: &str = "reims-vgpu: MTLCreateSystemDefaultDevice: metal2vulkan-runtime refused it (Intel(R) Iris(R) Xe Graphics: the device is below the runtime's floor: it lacks VkPhysicalDeviceFeatures.shaderInt64); refused (rt-refused-no-device)\nreims-graphics-pci: rvg_graphics_device_create: the host refused memory, a pipe, a thread or a GPU device\n";
    const CRASH: &str = "reims-vgpu: rt-diag imageblock first: formats [90, 65]\nreims-vgpu: exception 0xc0000005 at igvk64.dll+0x5cfab9 (an access violation), thread 2272; the process ends unless a handler takes it\nreims-vgpu: exception 0xc0000005 at igvk64.dll+0x5cfab9: called from igvk64.dll+0x5c42dd\nreims-vgpu: rt-diag\n";

    #[test]
    fn reads_the_log() {
        for (log, fault) in [
            (LOST, Some(Fault::DeviceLost)), (FLOOR, Some(Fault::BelowFloor)), (CRASH, Some(Fault::DriverCrash)),
            ("Unable to find a Vulkan driver\n", Some(Fault::NoVulkan)),
            ("reims-vgpu: exception 0xc0000005 at igvk64.dll+0x1: called from x\n", None),
            ("reims-vgpu: MTLCreateSystemDefaultDevice: metal2vulkan-runtime refused it (the translator refused it: InvalidDescriptor); refused (rt-refused-translation)\n", Some(Fault::BelowFloor)),
            ("WHPX: unknown msr 0xe7\nreims-vgpu INFO pool: 16088 MiB\n", None), ("", None),
            (&format!("{FLOOR}{LOST}"), Some(Fault::DeviceLost)), (&format!("{LOST}{FLOOR}"), Some(Fault::BelowFloor)),   // the newest wins
        ] {
            assert_eq!(fault_in_log(log), fault, "{log}");
        }
    }

    #[test]
    fn decides_what_to_do() {
        use {Action::*, Fault::*};
        for (fault, losses, macos27, want) in [
            (DriverCrash, 1, false, RestartOnGpu), (DriverCrash, 2, false, UseCompatible), (DeviceLost, 1, false, RestartOnGpu),
            (DeviceLost, 2, false, UseCompatible), (DeviceLost, 3, true, RestartOnGpu), (DeviceLost, 4, true, StopMacos),
            (BelowFloor, 0, false, UseCompatible), (BelowFloor, 0, true, TellUser), (NoVulkan, 0, false, TellUser),
        ] {
            assert_eq!(action(fault, losses, macos27), want);
        }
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
        assert_eq!((mode(toml), logs_enabled(toml), toml_text(toml, "display", "resolution")), (GPU, false, Some("1920x1080")));
        assert_eq!(mode("graphics = \"vmware-svga\"\n"), COMPATIBLE);
        assert_eq!(mode("graphics_extra = \"x\"\n"), GPU);
        assert_eq!(mode("[q35]\ngraphics = \"vmware-svga\"\n"), GPU);   // only the top level
        assert!(logs_enabled("[logs]\nenabled = true\nlevel = \"warn\"\n"));
        assert!(!logs_enabled("[audio]\nenabled = true\n[logs]\nlevel = \"warn\"\n"));
    }
}
