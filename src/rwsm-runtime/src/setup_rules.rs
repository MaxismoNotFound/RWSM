//! What setup decides and says, apart from the VM it drives (setup.rs).
use crate::graphics::toml_value;
use crate::guest::shell_quote;
use crate::{host, ssh};

/// Memory for the VM while macOS installs; an existing VM's own size stays.
pub fn memory_mib(host_mib: u64, vm_toml: &str) -> u64 {
    toml_value(vm_toml, "", "memory_mib").and_then(ssh::leading_number).filter(|n| (1..=1 << 20).contains(n))
        .unwrap_or(if host_mib <= 10 * 1024 { 4096 } else { 5120 })
}

pub fn enough_memory(available: u64, guest_mib: u64) -> bool { available >> 20 >= guest_mib + 256 }

/// Whether setup's log ends in an installation that is still going. Older versions didn't write
/// rwsm-installing. A new VM, a failed installer or the account setup isn't one.
pub fn was_installing(log: &str) -> bool {
    const ENDS: [&str; 11] = ["[downloading]", "[creating]", "[disk]", "[copying]", "[first_boot]", "[finishing]", "[ready]", "installer reported an error",
        "the installation stopped: macOS restarted into Recovery", "couldn't start the macOS installation command",
        "typing into the macOS installer kept arriving garbled"];
    log.lines().fold(false, |going, line| {
        if ["guest$ ", "/Resources/startosinstall", "--agreetolicense --volume"].iter().all(|t| line.contains(t)) { return true; }
        going && !ENDS.iter().any(|t| line.contains(t))
    })
}

/// How long something has stayed on the screen without 100 MB of disk growth since (the installer itself
/// is dark and writes ~20 GB, which must not count as a quiet wait).
#[derive(Default)]
pub struct Stuck { since: Option<(u64, u64)> }

impl Stuck {
    pub fn seconds(&mut self, shown: bool, now: u64, disk: u64) -> Option<u64> {
        if !shown { self.since = None; return None; }
        if self.since.is_none_or(|(_, size)| disk >= size + 100_000_000) { self.since = Some((now, disk)); }
        self.since.map(|(t, _)| now - t)
    }
}

/// macOS is fully written with this much on the disk.
pub const INSTALLED: u64 = 36_000_000_000;

/// The final Welcome animation hangs. Restarted once, on a new installation only.
pub fn welcome_restart_due(may_restart: bool, welcome_for: u64) -> bool { may_restart && welcome_for >= 120 }

/// The first sign-in hangs: SSH and sudo already work, so the offline setup succeeded, but for 3 minutes
/// there was no desktop, nor progress on a screen setup can click.
pub fn sign_in_restart_due(may_restart: bool, welcome_for: u64, stalled_for: u64) -> bool {
    welcome_restart_due(may_restart, welcome_for) || (may_restart && stalled_for >= 180)
}

/// The login window for a minute: check that automatic login is still set up. Also on a retry, when the
/// restarts above no longer happen.
pub fn auto_login_check_due(checked: bool, at_login_window: bool, stalled_for: u64) -> bool { !checked && at_login_window && stalled_for >= 60 }

/// Automatic login is set up, but macOS only uses it at boot: still at the login window, restart once.
pub fn auto_login_restart_due(ready: bool, restarted: bool, at_login_window: bool, stalled_for: u64, limit: u64) -> bool {
    ready && !restarted && at_login_window && stalled_for >= limit
}

/// Windows itself refused to run one of RWSM's programs: Smart App Control or a company's App Control
/// policy (os error 4551), a Group Policy (1260) or Defender (225). Retrying can't help.
fn blocked_by_windows(out: &str) -> Option<&'static str> {
    let has = |t| out.contains(t);
    if has("os error 4551") || has("Application Control policy") {
        return Some("Windows blocked one of RWSM's programs (Smart App Control or an App Control policy). Turn Smart App Control off in Windows Security > App & browser control > Smart App Control settings, or on a work PC ask its administrator to allow RWSM, then try again.");
    }
    if has("os error 1260") || has("blocked by group policy") {
        return Some("A Windows policy on this PC blocks RWSM's programs. On a work or school PC ask its administrator to allow RWSM, then try again.");
    }
    if has("os error 225") || has("contains a virus") {
        return Some("Windows Security stopped one of RWSM's programs as a threat. Allow it in Windows Security > Virus & threat protection > Protection history, then try again.");
    }
    None
}

/// What to tell the user when `reims-ctl create` fails. Mostly a server that the PC can't reach (Apple's catalog,
/// OpenCore on GitHub).
pub fn create_failure(out: &str) -> &'static str {
    let has = |t| out.contains(t);
    if let Some(blocked) = blocked_by_windows(out) { return blocked; }
    let unreachable = ["timeout", "connection refused", "Connection refused", "dns error", "failed to lookup address", "certificate"].iter().any(|&t| has(t));
    if unreachable && has("apple.com") {
        return "RWSM couldn't reach Apple's download server (swscan.apple.com). Check the internet connection. If this network blocks Apple's servers or needs a proxy, connect through a VPN, or choose \"Use an installer I already have…\". Downloaded parts are kept.";
    }
    if unreachable && (has("github.com") || has("OpenCore")) {
        return "RWSM couldn't download OpenCore from GitHub (github.com). Check the internet connection, or connect through a VPN if this network blocks GitHub, then try again. The macOS download is kept.";
    }
    if has("No space left") || has("not enough space") || has("os error 112") {
        return "The runtime's drive is full. Free some space or choose another storage location, then try again. Downloaded parts are kept.";
    }
    if unreachable {
        return "RWSM lost the connection while downloading. Check the internet connection and try again; the download carries on where it stopped.";
    }
    "macOS couldn't be prepared. Save a diagnostic report to check what went wrong, then try again."
}

pub const NO_VULKAN: &str = "Unable to find a Vulkan driver";

/// What to tell the user when QEMU exited at start. "It didn't start" left people waiting or retrying
/// for ever (no Vulkan driver; WHPX refusing the virtual CPU).
pub fn start_failure(out: &str, otherwise: &str) -> String {
    let has = |t| out.contains(t);
    let text = if let Some(blocked) = blocked_by_windows(out) { blocked }
    else if has(NO_VULKAN) || has("rt-refused-vulkan") || has("vkCreateInstance failed") {
        // The runtime is an x64 program there, which loads x64 Vulkan drivers only: Microsoft's pack
        // brings one over Direct3D 12.
        if host::is_arm64() {
            "RWSM's macOS graphics need Vulkan, which this ARM PC doesn't offer to x64 programs yet. Install \"OpenCL, OpenGL, and Vulkan Compatibility Pack\" from the Microsoft Store and the latest graphics driver for this PC, restart Windows and try again."
        } else {
            "This PC's graphics driver has no Vulkan support, which RWSM's macOS graphics need. Install the latest driver for your graphics card from Intel, AMD or NVIDIA (not \"Microsoft Basic Display Adapter\"), restart Windows and try again."
        }
    } else if has("Failed to bind socket") {   // files in the runtime's folder: AF_UNIX needs NTFS
        "QEMU couldn't create its control socket in the runtime's folder. Keep RWSM and its runtime on an internal NTFS drive (not exFAT, FAT32 or a network folder), then try again."
    } else if has("Failed to create a virtual processor") || has("Failed to enable nested virtualization") {
        "Windows refused to create the virtual CPU. Turn on virtualization (Intel VT-x / AMD SVM) in the BIOS, make sure Windows Hypervisor Platform is on and Windows is up to date, then restart and try again."
    } else if has("not enough memory") || has("Cannot allocate memory") || has("failed to allocate") {
        "Windows didn't have enough free memory to start macOS. Close other programs or lower the memory in Settings > Resources, then try again."
    } else { otherwise };
    text.to_string() + &nested_note()
}

/// Added to a failure when Windows itself is in a virtual machine.
pub fn nested_note() -> String {
    host::virtual_machine().map_or_else(String::new, |vm| format!(" Windows itself is running in a virtual machine ({vm}). RWSM needs to run on a real PC: inside a virtual machine its macOS gets no graphics acceleration and unreliable timers, and setup cannot finish."))
}

/// The name of a complete offline installer that reims-ctl made.
pub fn is_installer(name: &str) -> bool {
    name.strip_suffix("-offline-installer.img").is_some_and(|n| n.starts_with("macOS-"))
}

/// "macOS-Tahoe-26.7.3-25G342-offline-installer.img" -> "macOS Tahoe 26.7.3"
pub fn macos_name(installer: &str) -> String {
    installer.split('-').take(3).collect::<Vec<_>>().join(" ")
}

/// POSIX cksum.
fn cksum(text: &[u8]) -> u32 {
    let length = std::iter::successors(Some(text.len()), |n| Some(n >> 8)).take_while(|&n| n > 0).map(|n| n as u8);
    !text.iter().copied().chain(length).fold(0u32, |crc, byte| {
        (0..8).fold(crc ^ (byte as u32) << 24, |c, _| (c << 1) ^ if c & 0x8000_0000 != 0 { 0x04c1_1db7 } else { 0 })
    })
}

/// Shell text that writes an ASCII script to a file in Recovery and checks it before anything runs it. Only
/// Bash 3.2's own commands: Recovery may have neither base64 nor cksum. Short lines, as it is typed.
pub fn transfer(script: &str, path: &str) -> String {
    let destination = shell_quote(path);
    let mut command = String::from(r#"rwsm_crc(){
local LC_ALL=C c b i n=0 v=0 l;
while IFS= read -r -n 1 c; do
if [ -z "$c" ]; then b=10; else printf -v b '%d' "'$c"; fi;
v=$((v^(b<<24)));
for ((i=0;i<8;i++)); do v=$((((v<<1)^((v&2147483648)?79764919:0))&4294967295)); done;
n=$((n+1)); done;
l=$n; while [ "$l" -gt 0 ]; do
v=$((v^((l&255)<<24)));
for ((i=0;i<8;i++)); do v=$((((v<<1)^((v&2147483648)?79764919:0))&4294967295)); done;
l=$((l>>8)); done; printf '%u %u' "$((~v&4294967295))" "$n";
};
{
"#);
    let mut rest = script;
    while !rest.is_empty() {
        let mut count = rest.len().min(320);
        while !rest.is_char_boundary(count) || shell_quote(&rest[..count]).len() > 384 { count -= 1; }
        command += &format!("printf %s {} &&\n", shell_quote(&rest[..count]));
        rest = &rest[count..];
    }
    command + &format!(":\n}} > {destination} &&\nset -- $(rwsm_crc < {destination}) &&\n[ \"$1:$2\" = \"{}:{}\" ] || {{ echo 'Recovery script transfer verification failed; no installer commands were executed.' >&2; false; }}",
        cksum(script.as_bytes()), script.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn sizes_memory() {
        assert_eq!((memory_mib(8077, ""), memory_mib(16384, "")), (4096, 5120));
        assert_eq!((memory_mib(8077, "memory_mib = 5120\n"), memory_mib(16384, "memory_mib=8192 # existing runtime\n")), (5120, 8192));
        assert!(!enough_memory(4096 << 20, 4096) && enough_memory(4352 << 20, 4096));
    }

    #[test]
    fn knows_an_unfinished_installation() {
        let launch = "19:16:10 guest$ A=/Applications/Install.app; \"$A/Contents/Resources/startosinstall\" --agreetolicense --volume \"$V\"\n";
        assert!(was_installing(&format!("{launch}22:20:23 [booting] Starting the macOS installer\n22:22:18 [failed] RWSM couldn't take control of the macOS installer.\n")));
        assert!(!was_installing("[booting] Starting the macOS installer\n"));
        for end in ["[failed] The macOS installer reported an error before first boot.", "[first_boot] Setting up macOS", "[downloading] Downloading macOS",
            "[failed] RWSM's typing into the macOS installer kept arriving garbled. Save a diagnostic report.", "the installation stopped: macOS restarted into Recovery"] {
            assert!(!was_installing(&format!("{launch}{end}\n")), "{end}");
        }
    }

    #[test]
    fn waits_for_a_quiet_disk() {
        // Dark from the installer (20 GB) through a black first boot (39 GB, then quiet).
        const LIMIT: u64 = 45 * 60;
        let (mut dark, mut size) = (Stuck::default(), 20_000_000_000);
        for t in (0..3600).step_by(10) { size += 53_000_000; assert!(dark.seconds(true, t, size).unwrap() < LIMIT); }
        let fired = (3600..).step_by(10).find(|&t| dark.seconds(true, t, size + t % 50 * 1000).unwrap() >= LIMIT).unwrap();
        assert!((3580 + LIMIT..3660 + LIMIT).contains(&fired));
        // A picture in between starts over; writing its log doesn't.
        let mut recovery = Stuck::default();
        assert_eq!(recovery.seconds(true, 180, 6_200_000_000), Some(0));
        assert_eq!(recovery.seconds(true, 300, 6_205_000_000), Some(120));
        assert_eq!(recovery.seconds(false, 310, 6_200_000_000), None);
        assert_eq!(recovery.seconds(true, 320, 6_200_000_000), Some(0));
    }

    #[test]
    fn restarts_once_at_most() {
        assert!(!welcome_restart_due(true, 119) && welcome_restart_due(true, 120) && !welcome_restart_due(false, 1200));
        assert!(!sign_in_restart_due(true, 119, 179) && sign_in_restart_due(true, 120, 0) && sign_in_restart_due(true, 0, 180) && !sign_in_restart_due(false, 1200, 1200));
        assert!(!auto_login_check_due(false, true, 59) && auto_login_check_due(false, true, 60) && !auto_login_check_due(true, true, 600) && !auto_login_check_due(false, false, 600));
        assert!(!auto_login_restart_due(true, false, true, 179, 180) && auto_login_restart_due(true, false, true, 180, 180));
        assert!(!auto_login_restart_due(true, true, true, 600, 180) && !auto_login_restart_due(false, false, true, 600, 180) && !auto_login_restart_due(true, false, false, 600, 180));
    }

    #[test]
    fn explains_failures() {
        assert!(create_failure("reims-ctl: fetch https://swscan.apple.com/content/catalogs/x.sucatalog.gz: timeout: connect").contains("swscan.apple.com"));
        assert!(create_failure("reims-ctl: https://github.com/acidanthera/OpenCorePkg/releases/x.zip: timeout: connect (gave up)").contains("GitHub"));
        assert!(create_failure("write: No space left on device").contains("full"));
        assert!(create_failure("something else").contains("Save a diagnostic report"));
        assert!(create_failure("An Application Control policy has blocked this file. (os error 4551)").contains("Smart App Control"));
        assert!(start_failure(NO_VULKAN, "").contains("Vulkan") && start_failure("Failed to bind socket", "").contains("NTFS") && start_failure("?", "It failed.").starts_with("It failed."));
        let name = "macOS-Tahoe-26.7.3-25G342-offline-installer.img";
        assert!(is_installer(name) && !is_installer(&format!("{name}.part")) && !is_installer("InstallAssistant.img") && !is_installer("-offline-installer.img"));
        assert_eq!(macos_name(name), "macOS Tahoe 26.7.3");
    }

    #[test]
    fn transfers_scripts_exactly_or_not_at_all() {
        assert_eq!((cksum(b"123456789"), cksum(b"")), (930766865, 4294967295));
        assert!(transfer(&"x".repeat(6000), "/tmp/a.sh").len() < 7500);
        for text in ["x".repeat(6000), "'".repeat(1000)] { assert!(transfer(&text, "/tmp/a.sh").lines().all(|l| l.len() < 512)); }

        let bash = std::path::Path::new("C:\\Program Files\\Git\\bin\\bash.exe");
        if !bash.exists() { eprintln!("no Git bash: the transfer itself wasn't run"); return; }
        let folder = std::env::temp_dir().join(format!("rwsm-transfer-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str| folder.join(name).to_string_lossy().replace('\\', "/");
        let (target, marker, harness, errors) = (file("received.sh"), file("executed"), file("test.sh"), file("copy.log"));
        let script = format!("#!/bin/sh\n# quotes ' and backslashes \\ and percent % and !\n#{}\nprintf success > {}\n", "x".repeat(6000), shell_quote(&marker));
        let good = transfer(&script, &target);
        let run = |transfer: &str| {   // no programs to be found while it transfers and checks
            let _ = std::fs::remove_file(&marker);
            std::fs::write(&harness, format!("export PATH=/nonexistent\n(\n{transfer} &&\nPATH=/usr/bin sh {}\n) > {} 2>&1\n", shell_quote(&target), shell_quote(&errors))).unwrap();
            let done = Command::new(bash).arg(&harness).status().unwrap().success();
            (done, std::path::Path::new(&marker).exists())
        };
        assert_eq!(run(&good), (true, true));
        let first = good.find("printf %s '").unwrap() + 11;
        let (mut corrupt, mut short) = (good.clone(), good.clone());
        corrupt.replace_range(first..=first, "A");
        short.remove(first);
        for bad in [corrupt, short] {
            assert_eq!(run(&bad), (false, false));
            assert!(std::fs::metadata(&errors).unwrap().len() > 0);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
