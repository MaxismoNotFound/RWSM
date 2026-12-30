//! Makes a new VM: Apple's installer, OpenCore, the firmware, an empty disk and vm.toml, which comes last,
//! as a folder without it is one that wasn't finished.
use super::bootimage::{self, Identity, Parts};
use super::{apple, config, disk, image, installers, Failure, Problem};
use crate::graphics::GPU;
use crate::net::{self, get, hex, sha256, Request, Sha256};
use crate::win;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

/// OpenCore, its boot menu's pictures, and the UEFI firmware for QEMU (EDK2's OVMF, as Arch Linux builds
/// it). Each is checked before use, so that they can come from anywhere.
const OPENCORE: (&str, &str, &str) = ("OpenCore-1.0.8-RELEASE.zip", "https://github.com/acidanthera/OpenCorePkg/releases/download/1.0.8/OpenCore-1.0.8-RELEASE.zip",
    "2011e8b7216ecb2645d97ea710df965947edd406846e92050b9bc4190be6d27b");
const OVMF: (&str, &str, &str) = ("edk2-ovmf-202608-1-any.pkg.tar.zst", "https://archive.archlinux.org/packages/e/edk2-ovmf/edk2-ovmf-202608-1-any.pkg.tar.zst",
    "bee34c6036ebd0e96562b7330d2d3ddf75e240cfc44a6d506a5ccb6390eafb91");
/// GitHub makes this archive on request and may pack it differently one day: the files in it are checked.
const PICTURES: (&str, &str) = ("OcBinaryData-32500d5e.zip", "https://github.com/acidanthera/OcBinaryData/archive/32500d5e3313f11cad00351ba1c6f9a4aa6cb0f7.zip");
const PICTURES_SHA256: &str = "c2ef53634ec8924a4a0d6f4fc34cb56b7c4886e2b0252dc385b74fa66519c6c8";

fn boot_files(root: &Path) -> PathBuf { root.join("cache\\boot-files") }

/// A download, kept in the cache; `right` says whether it is whole.
fn fetch<T>(root: &Path, name: &str, url: &str, unreachable: Problem, right: impl Fn(&[u8]) -> Option<T>) -> Result<T, Failure> {
    let file = boot_files(root).join(name);
    if let Some(found) = fs::read(&file).ok().and_then(|bytes| right(&bytes)) { return Ok(found); }
    let bytes = get(&Request { url, agent: "RWSM", ..Default::default() }, 256 << 20)
        .map_err(|e| Failure { problem: if matches!(e, net::Error::Stopped(_)) { Problem::Other } else { unreachable }, detail: format!("{name}: {e}") })?;
    let found = right(&bytes).ok_or_else(|| Failure { problem: Problem::Other, detail: format!("{name}: its checksum is wrong ({})", hex(&sha256(&bytes))) })?;
    fs::create_dir_all(boot_files(root))?;
    fs::write(file, bytes)?;
    Ok(found)
}

fn with_sum(sum: &'static str) -> impl Fn(&[u8]) -> Option<Vec<u8>> { move |bytes| (hex(&sha256(bytes)) == sum).then(|| bytes.to_vec()) }

/// The files of a ZIP whose names this maps to new ones.
fn unzip(bytes: &[u8], name: impl Fn(&str) -> Option<String>) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() { continue; }
        let Some(name) = entry.name().ok().and_then(|n| name(&n)) else { continue };
        let mut text = Vec::new();
        entry.read_to_end(&mut text).map_err(|e| e.to_string())?;
        found.push((name, text));
    }
    found.sort();
    Ok(found)
}

/// The look and sounds of OpenCore's boot menu, by their path in the image.
fn pictures(zip: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    unzip(zip, |name| {
        let name = name.split_once('/')?.1;
        let wanted = ["Resources/Font/", "Resources/Label/", "Resources/Image/Acidanthera/GoldenGate/", "Resources/Audio/OCEFIAudio_VoiceOver_Boot.mp3"].iter().any(|w| name.starts_with(w));
        wanted.then(|| format!("EFI/OC/{name}"))
    })
}

fn sum_of(files: &[(String, Vec<u8>)]) -> String {
    let mut hash = Sha256::default();
    for (name, bytes) in files {
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    hex(&hash.finish())
}

fn opencore(root: &Path) -> Result<Parts, Failure> {
    let (name, url, sum) = OPENCORE;
    let zip = fetch(root, name, url, Problem::GitHub, with_sum(sum))?;
    let mut files = unzip(&zip, |name| {
        let name = name.strip_prefix("X64/").unwrap_or(name);
        let wanted = name == "Docs/Sample.plist" || name == format!("Docs/AcpiSamples/Binaries/{}", bootimage::ACPI_TABLE) || name == "EFI/OC/OpenCore.efi"
            || name.starts_with("EFI/BOOT/") || name.starts_with("EFI/OC/.content")
            || name.strip_prefix("EFI/OC/Drivers/").is_some_and(|d| bootimage::DRIVERS.contains(&d));
        wanted.then(|| name.to_string())
    })?;
    let mut take = |wanted: &str| files.iter().position(|(name, _)| name.starts_with("Docs/") && name.ends_with(wanted)).map(|i| files.remove(i).1)
        .ok_or_else(|| Failure::from(format!("OpenCore's archive has no {wanted}")));
    let (sample, table) = (take("Sample.plist")?, take(bootimage::ACPI_TABLE)?);
    files.push((format!("EFI/OC/ACPI/{}", bootimage::ACPI_TABLE), bootimage::acpi_table(&table)?));
    let (name, url) = PICTURES;
    files.extend(fetch(root, name, url, Problem::GitHub, |zip| pictures(zip).ok().filter(|p| sum_of(p) == PICTURES_SHA256))?);
    Ok(Parts { files, sample })
}

/// A file of a tar archive.
fn from_tar<'a>(tar: &'a [u8], wanted: &str) -> Option<&'a [u8]> {
    let mut rest = tar;
    while rest.len() >= 512 {
        let text = |from: usize, length: usize| std::str::from_utf8(&rest[from..from + length]).ok().map(|t| t.trim_matches(['\0', ' ']));
        let size = usize::from_str_radix(text(124, 12)?, 8).unwrap_or(0);
        let (_, body) = rest.split_at(512);
        if text(0, 100)? == wanted { return body.get(..size); }
        rest = body.get(size.next_multiple_of(512)..)?;
    }
    None
}

/// The UEFI firmware's code and its empty settings.
fn firmware(root: &Path) -> Result<[Vec<u8>; 2], Failure> {
    let (name, url, sum) = OVMF;
    let package = fetch(root, name, url, Problem::Connection, with_sum(sum))?;
    let mut tar = Vec::new();
    ruzstd::decoding::StreamingDecoder::new(package.as_slice()).map_err(|e| e.to_string())?.read_to_end(&mut tar)?;
    let file = |name: &str| from_tar(&tar, &format!("usr/share/edk2/x64/{name}")).map(<[u8]>::to_vec).ok_or_else(|| Failure::from(format!("the firmware's package has no {name}")));
    Ok([file("OVMF_CODE.4m.fd")?, file("OVMF_VARS.4m.fd")?])
}

const BASE34: &str = "0123456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// Whether a logic board number's check character is right (OpenCore's macserial/FORMAT.md).
fn board_is_right(board: &str) -> bool {
    let sum = board.chars().rev().enumerate().try_fold(0, |sum, (i, c)| Some(sum + BASE34.find(c)? * if i % 2 == 1 { 3 } else { 1 }));
    sum.is_some_and(|s| s % 34 == 0)
}

/// A new iMac20,1 (serial numbers as in OpenCore's macserial/FORMAT.md), made in the second half of 2020.
fn new_identity() -> Identity {
    const WEEKS: &str = "123456789CDFGHJKLMNPQRTVWX";
    let week = win::random_text(WEEKS, 1);
    let number = WEEKS.find(&week).unwrap_or(0) + 27;
    let board = format!("C020{number}{}GUPHC1A", win::random_text("0123456789", 3));
    let board = BASE34.chars().map(|c| format!("{board}{c}")).find(|b| board_is_right(b)).expect("one of the 34 is right");
    let id = hex(&disk::random_uuid()).to_uppercase();
    let mut mac = [0x52, 0x54, 0, 0, 0, 0];
    mac[3..].copy_from_slice(&disk::random::<3>());
    Identity {
        serial: format!("C02D{week}0{}PN5T", win::random_text(BASE34, 2)), board, mac,
        uuid: format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..]),
    }
}

pub struct New { pub installer: Option<PathBuf>, pub cpus: usize, pub memory_mib: u64, pub ssh_port: u16 }

/// Makes the VM in its folder, which must be free. It has no network and no sound: Setup Assistant can
/// speak its questions. `progress` gets the bytes of Apple's download done and all of them.
pub fn create(root: &Path, vm: &str, new: &New, progress: &dyn Fn(u64, u64)) -> Result<(), Failure> {
    let folder = super::dir(root, vm);
    // The small ones first: an unreachable server shows before 19 GB are downloaded.
    let (parts, [code, vars]) = (opencore(root)?, firmware(root)?);
    let installer = match &new.installer { Some(file) => file.clone(), None => apple::make_installer(&installers(root), progress)? };
    fs::create_dir_all(&folder)?;
    let identity = new_identity();
    let raw = folder.join("opencore.raw");
    bootimage::make(root, &raw, &parts, &identity, GPU)?;
    let boot = bootimage::first_image(&folder);
    image::pack(&image::Disk::open(&raw, "raw", false)?, &boot)?;
    fs::remove_file(&raw)?;
    image::create(&folder.join("disk.qcow2"), 128 << 30)?;
    fs::write(folder.join("OVMF_CODE.fd"), code)?;
    fs::write(folder.join("OVMF_VARS.fd"), vars)?;
    // Before vm.toml says that the VM is made: a power cut would leave them empty.
    for file in [&boot, &folder.join("disk.qcow2"), &folder.join("OVMF_CODE.fd"), &folder.join("OVMF_VARS.fd")] { fs::OpenOptions::new().write(true).open(file)?.sync_all()?; }

    let mac = identity.mac.map(|b| format!("{b:02x}")).join(":");
    let mut toml = config::Toml::parse(&format!(r#"name = "{vm}"
profile = "q35-x86_64"
cpus = {}
memory_mib = {}
disk = "disk.qcow2"
disk_format = "qcow2"
stop_timeout_secs = 90
graphics = "{GPU}"
extra_args = []

[display]
resolution = "1920x1080"

[audio]
enabled = false

[network]
enabled = false
mac = "{mac}"
ssh_port = {}

[logs]
enabled = false
level = "warn"

[q35]
opencore = "opencore.qcow2"
opencore_format = "qcow2"
firmware_code = "OVMF_CODE.fd"
firmware_vars = "OVMF_VARS.fd"
"#, new.cpus, new.memory_mib, new.ssh_port))?;
    toml.set("q35", "installer", installer.to_string_lossy().as_ref());
    Ok(toml.save(&folder)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_mac_of_its_own() {
        for _ in 0..50 {
            let mac = new_identity();
            assert_eq!((mac.serial.len(), mac.board.len(), mac.uuid.len(), mac.mac[0]), (12, 17, 36, 0x52));
            assert!(board_is_right(&mac.board) && !board_is_right(&mac.board.replacen("C02", "C03", 1)), "{}", mac.board);
        }
        // Made by OpenCore's macserial.
        assert!(board_is_right("C02240501GUPHC1AD") && board_is_right("C02235301QXPHC1A8") && !board_is_right("C02240501GUPHC1AE") && !board_is_right("O"));
    }

    #[test]
    fn reads_a_tar() {
        let mut tar = Vec::new();
        for (name, text) in [("a/b", "x".repeat(600)), ("c", "hello".into())] {
            let mut head = vec![0u8; 512];
            head[..name.len()].copy_from_slice(name.as_bytes());
            head[124..135].copy_from_slice(format!("{:011o}", text.len()).as_bytes());
            tar.extend(head);
            tar.extend(text.as_bytes());
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.resize(tar.len() + 1024, 0);
        assert_eq!((from_tar(&tar, "c"), from_tar(&tar, "a/b").map(<[u8]>::len), from_tar(&tar, "d")), (Some(b"hello".as_slice()), Some(600), None));
        assert_eq!(from_tar(&tar[..1100], "c"), None);
    }

    /// Makes a VM without macOS's download in RWSM_TEST_FOLDER, an RWSM folder, from the real files.
    #[test]
    #[ignore]
    fn makes_a_vm() {
        let root = PathBuf::from(std::env::var_os("RWSM_TEST_FOLDER").expect("RWSM_TEST_FOLDER"));
        let new = New { installer: Some("C:\\none.img".into()), cpus: 4, memory_mib: 4096, ssh_port: 2222 };
        create(&root, "test", &new, &|_, _| ()).unwrap_or_else(|e| panic!("{:?}", e));
    }
}
