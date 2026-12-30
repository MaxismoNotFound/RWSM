//! The disk the VM starts from: OpenCore, its settings and macOS's graphics drivers. The settings hold the
//! Mac's identity (serial number, board, ROM), so an image is only ever changed in a copy, never made again.
use super::config::{self, Toml};
use super::disk::{self, Part, Place};
use super::image;
use crate::metal;
use crate::{graphics, opencore};
use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use plist::{Dictionary, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const SETTINGS: &str = "EFI/OC/config.plist";
const KEXTS: &str = "EFI/OC/Kexts";
/// The image RWSM writes when it changes one; the first is a qcow2.
const CHANGED: &str = "opencore.img";

struct Image(FileSystem<Part<File>>);

impl Image {
    fn open(path: &Path, write: bool) -> io::Result<Image> {
        let mut file = OpenOptions::new().read(true).write(write).open(path)?;
        let place = disk::first_partition(&mut file)?;
        Ok(Image(FileSystem::new(Part::new(file, place)?, FsOptions::new())?))
    }

    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.0.root_dir().open_file(name)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let root = self.0.root_dir();
        for (at, _) in name.match_indices('/') { root.create_dir(&name[..at])?; }
        let mut file = root.create_file(name)?;
        file.truncate()?;
        file.write_all(bytes)?;
        file.flush()
    }

    /// Removes a folder with all in it, if it is there.
    fn remove_folder(&self, name: &str) -> io::Result<()> {
        let Ok(folder) = self.0.root_dir().open_dir(name) else { return Ok(()) };
        let entries: Vec<_> = folder.iter().filter_map(Result::ok).map(|e| (e.file_name(), e.is_dir())).filter(|(n, _)| n != "." && n != "..").collect();
        for (entry, is_folder) in entries {
            let path = format!("{name}/{entry}");
            if is_folder { self.remove_folder(&path)?; } else { self.0.root_dir().remove(&path)?; }
        }
        self.0.root_dir().remove(name)
    }

    fn settings(&self) -> Result<Value, String> { plist::from_bytes(&self.read(SETTINGS).map_err(|e| e.to_string())?).map_err(|e| format!("OpenCore's settings can't be read: {e}")) }

    fn save(&self, settings: &Value) -> Result<(), String> {
        let mut text = Vec::new();
        settings.to_writer_xml(&mut text).map_err(|e| e.to_string())?;
        self.write(SETTINGS, &text).map_err(|e| e.to_string())
    }

    fn close(self) -> io::Result<()> { self.0.unmount() }
}

/// A value inside others, as "Misc/Boot/ShowPicker".
fn at<'a>(settings: &'a mut Value, path: &str) -> Result<&'a mut Value, String> {
    path.split('/').try_fold(settings, |v, key| v.as_dictionary_mut()?.get_mut(key)).ok_or_else(|| format!("OpenCore's settings have no {path}"))
}

fn set(settings: &mut Value, path: &str, value: impl Into<Value>) -> Result<(), String> { *at(settings, path)? = value.into(); Ok(()) }

fn entry(values: &[(&str, Value)]) -> Value { Value::Dictionary(values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()) }
fn data(bytes: &[u8]) -> Value { Value::Data(bytes.into()) }

/// One driver's files, by their path in it.
struct Kext { name: String, files: Vec<(String, Vec<u8>)> }

/// RWSM's extension with what RWSM found out about macOS's Metal driver.
fn kexts_for(root: &Path) -> Result<Vec<Kext>, String> {
    let mut kexts = read_kexts(&super::kexts(root)?).map_err(|e| format!("macOS's graphics drivers can't be read: {e}"))?;
    if let Ok(entry) = fs::read(metal::entry_file(root)) { for (_, file) in kexts.iter_mut().flat_map(|k| &mut k.files) { metal::fill(file, &entry); } }
    Ok(kexts)
}

fn read_kexts(folder: &Path) -> io::Result<Vec<Kext>> {
    fn walk(folder: &Path, inside: &str, files: &mut Vec<(String, Vec<u8>)>) -> io::Result<()> {
        for e in fs::read_dir(folder)? {
            let e = e?;
            let path = format!("{inside}{}", e.file_name().to_string_lossy());
            if e.file_type()?.is_dir() { walk(&e.path(), &format!("{path}/"), files)?; } else { files.push((path, fs::read(e.path())?)); }
        }
        Ok(())
    }
    let mut all = Vec::new();
    for e in fs::read_dir(folder)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".kext") { continue; }
        let mut files = Vec::new();
        walk(&e.path(), "", &mut files)?;
        all.push(Kext { name, files });
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

/// What an image should hold.
struct Wanted<'a> {
    kexts: &'a [Kext],
    /// These drivers are in it, or none of them is (for the graphics that don't use them).
    loaded: bool,
    /// Whether it asks which system to start.
    menu: Option<bool>,
}

fn is_as_wanted(image: &Image, settings: &mut Value, wanted: &Wanted) -> Result<bool, String> {
    let named = |settings: &mut Value, name: &str| Ok::<_, String>(at(settings, "Kernel/Add")?.as_array().is_some_and(|all| all.iter().any(|k| bundle(k) == Some(name))));
    for kext in wanted.kexts {
        if named(settings, &kext.name)? != wanted.loaded { return Ok(false); }
        if wanted.loaded && !kext.files.iter().all(|(name, bytes)| image.read(&format!("{KEXTS}/{}/{name}", kext.name)).is_ok_and(|there| there == *bytes)) { return Ok(false); }
    }
    for name in super::OLD_KEXTS { if named(settings, name)? { return Ok(false); } }
    Ok(wanted.menu.is_none() || at(settings, "Misc/Boot/ShowPicker")?.as_boolean() == wanted.menu)
}

fn bundle(entry: &Value) -> Option<&str> { entry.as_dictionary()?.get("BundlePath")?.as_string() }

fn make_as_wanted(image: &Image, settings: &mut Value, wanted: &Wanted) -> Result<(), String> {
    for name in super::OLD_KEXTS {
        image.remove_folder(&format!("{KEXTS}/{name}")).map_err(|e| e.to_string())?;
        at(settings, "Kernel/Add")?.as_array_mut().ok_or("OpenCore's settings list no drivers")?.retain(|k| bundle(k) != Some(name));
    }
    for kext in wanted.kexts {
        image.remove_folder(&format!("{KEXTS}/{}", kext.name)).map_err(|e| e.to_string())?;
        let all = at(settings, "Kernel/Add")?.as_array_mut().ok_or("OpenCore's settings list no drivers")?;
        if !wanted.loaded { all.retain(|k| bundle(k) != Some(&kext.name)); continue; }
        if !all.iter().any(|k| bundle(k) == Some(&kext.name)) {
            let program = format!("Contents/MacOS/{}", kext.name.trim_end_matches(".kext"));
            all.push(entry(&[("Arch", "x86_64".into()), ("BundlePath", kext.name.as_str().into()), ("Comment", "macOS's graphics".into()), ("Enabled", true.into()),
                ("ExecutablePath", if kext.files.iter().any(|(name, _)| *name == program) { program.as_str() } else { "" }.into()),
                ("MaxKernel", "".into()), ("MinKernel", "20.0.0".into()), ("PlistPath", "Contents/Info.plist".into())]));
        }
        for (name, bytes) in &kext.files { image.write(&format!("{KEXTS}/{}/{name}", kext.name), bytes).map_err(|e| e.to_string())?; }
    }
    if let Some(menu) = wanted.menu { set(settings, "Misc/Boot/ShowPicker", menu)?; }
    image.save(settings)
}

/// Puts the drivers for these graphics into the image vm.toml names, or takes them out, and turns its menu
/// on or off. A changed copy replaces it, in one step; the image before stays as opencore.old.img.
/// True: vm.toml names the new one.
pub fn update(root: &Path, vm_dir: &Path, toml: &Toml, graphics: &str, menu: Option<bool>) -> Result<bool, String> {
    let active = toml.text("q35", "opencore").ok_or("vm.toml names no boot image")?;
    let kexts = kexts_for(root)?;
    let wanted = Wanted { kexts: &kexts, loaded: graphics == graphics::GPU, menu };
    let (from, copy) = (vm_dir.join(active), vm_dir.join("opencore.img.new"));
    let changed = change_copy(&from, toml.text("q35", "opencore_format") == Some("raw"), &copy, &wanted);
    if !matches!(changed, Ok(true)) {
        let _ = fs::remove_file(&copy);
        return changed;
    }
    let to = vm_dir.join(CHANGED);
    if to.exists() && !opencore::copy_whole(&to, &vm_dir.join("opencore.old.img")) { return Err("the boot image before couldn't be kept".into()); }
    fs::rename(&copy, &to).map_err(|e| format!("the changed boot image can't be put in place: {e}"))?;
    config::change(vm_dir, |t| { t.set("q35", "opencore", CHANGED); t.set("q35", "opencore_format", "raw"); })?;
    Ok(true)
}

fn change_copy(from: &Path, raw: bool, copy: &Path, wanted: &Wanted) -> Result<bool, String> {
    let error = |e: io::Error| format!("the boot image can't be changed: {e}");
    if !raw { image::unpack(&image::Disk::open(from, "qcow2", false)?, copy).map_err(error)?; }
    {
        let image = Image::open(if raw { from } else { copy }, false).map_err(|e| format!("the boot image {} can't be read: {e}", from.display()))?;
        if is_as_wanted(&image, &mut image.settings()?, wanted)? { return Ok(false); }
    }
    if raw { fs::copy(from, copy).map_err(error)?; }
    let image = Image::open(copy, true).map_err(error)?;
    let mut settings = image.settings()?;
    make_as_wanted(&image, &mut settings, wanted)?;
    image.close().map_err(error)?;
    // Read again from the file: nothing starts from an image that isn't right.
    let image = Image::open(copy, false).map_err(error)?;
    if !is_as_wanted(&image, &mut image.settings()?, wanted)? { return Err("the changed boot image isn't right".into()); }
    File::options().write(true).open(copy).and_then(|f| f.sync_all()).map_err(error)?;
    Ok(true)
}

/// An RWSM update can bring newer drivers than those in the image. True: vm.toml names a new one.
pub fn update_drivers(root: &Path, vm_dir: &Path, toml: &Toml) -> Result<bool, String> {
    let graphics = toml.text("", "graphics").unwrap_or(graphics::GPU);
    if graphics != graphics::GPU { return Ok(false); }
    update(root, vm_dir, toml, graphics, None)
}

/// What makes this Mac itself to macOS and Apple.
pub struct Identity { pub serial: String, pub board: String, pub uuid: String, pub mac: [u8; 6] }

/// OpenCore's own files for a new image, by their path in it, and its sample of the settings.
pub struct Parts { pub files: Vec<(String, Vec<u8>)>, pub sample: Vec<u8> }

/// Makes the image of a new VM.
pub fn make(root: &Path, to: &Path, parts: &Parts, identity: &Identity, graphics: &str) -> Result<(), String> {
    let error = |e: io::Error| format!("the boot image can't be made: {e}");
    const SIZE: u64 = 128 << 20;
    let place = Place { start: 1 << 20, length: SIZE - (2 << 20) };
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(to).map_err(error)?;
    file.set_len(SIZE).map_err(error)?;
    disk::write_gpt(&mut file, SIZE, &[(disk::EFI_SYSTEM, "EFI System Partition", place)]).map_err(error)?;
    // Setup finds macOS's disk by the names of the others.
    let options = FormatVolumeOptions::new().fat_type(FatType::Fat32).bytes_per_cluster(512).volume_label(*b"OPENCORE   ").volume_id(u32::from_le_bytes(disk::random()));
    fatfs::format_volume(Part::new(&file, place).map_err(error)?, options).map_err(error)?;
    drop(file);
    let image = Image::open(to, true).map_err(error)?;
    for (name, bytes) in &parts.files { image.write(name, bytes).map_err(error)?; }
    let kexts = kexts_for(root)?;
    make_as_wanted(&image, &mut settings(&parts.sample, identity)?, &Wanted { kexts: &kexts, loaded: graphics == graphics::GPU, menu: Some(false) })?;
    image.close().map_err(error)
}

/// OpenCore's drivers macOS's start needs, in the order they load.
pub const DRIVERS: [&str; 6] = ["OpenRuntime.efi", "OpenHfsPlus.efi", "OpenCanopy.efi", "AudioDxe.efi", "OpenPartitionDxe.efi", "ResetNvramEntry.efi"];
pub const ACPI_TABLE: &str = "SSDT-EC-USBX.aml";

/// The settings of a new VM, from OpenCore's sample.
fn settings(sample: &[u8], identity: &Identity) -> Result<Value, String> {
    let mut all: Value = plist::from_bytes(sample).map_err(|e| format!("OpenCore's sample settings can't be read: {e}"))?;
    let s = &mut all;
    s.as_dictionary_mut().ok_or("OpenCore's sample settings are empty")?.retain(|key, _| !key.starts_with('#'));
    for list in ["ACPI/Add", "ACPI/Delete", "ACPI/Patch", "Booter/MmioWhitelist", "Booter/Patch", "Kernel/Add", "Kernel/Block", "Kernel/Force", "Kernel/Patch",
        "Misc/BlessOverride", "Misc/Entries", "Misc/Tools", "UEFI/ReservedMemory"] { set(s, list, Vec::new())?; }
    set(s, "DeviceProperties/Add", Dictionary::new())?;
    set(s, "ACPI/Add", vec![entry(&[("Comment", "The devices macOS's USB power needs".into()), ("Enabled", true.into()), ("Path", ACPI_TABLE.into())])])?;

    // QEMU's firmware has a memory map that macOS takes as it is.
    set(s, "Booter/Quirks/FixupAppleEfiImages", false)?;
    set(s, "Booter/Quirks/SetupVirtualMap", false)?;

    // A processor macOS 26 knows (Skylake), whatever the PC has; no power management.
    let mut id = [0u8; 16];
    id[..4].copy_from_slice(&0x0005_0654u32.to_le_bytes());
    set(s, "Kernel/Emulate/Cpuid1Data", data(&id))?;
    id[..4].copy_from_slice(&0x00ff_ffffu32.to_le_bytes());
    set(s, "Kernel/Emulate/Cpuid1Mask", data(&id))?;
    set(s, "Kernel/Emulate/DummyPowerManagement", true)?;
    // macOS's services (Apple Account among them) refuse a Mac whose kern.hv_vmm_present is 1. Two of the
    // kernel's names change places, each found with the name stored before it.
    let swap = |before: &str, from: &str, to: &str| entry(&[("Arch", "x86_64".into()), ("Base", "".into()), ("Comment", format!("kern.{from} is read as kern.{to}").into()), ("Count", 1.into()),
        ("Enabled", true.into()), ("Find", data(format!("{before}\0{from}\0").as_bytes())), ("Identifier", "kernel".into()), ("Limit", 0.into()), ("Mask", data(b"")),
        ("MaxKernel", "".into()), ("MinKernel", "".into()), ("Replace", data(format!("{before}\0{to}\0").as_bytes())), ("ReplaceMask", data(b"")), ("Skip", 0.into())]);
    set(s, "Kernel/Patch", vec![swap("hibernatehidready", "hibernatecount", "hv_vmm_present"), swap("boot session UUID", "hv_vmm_present", "hibernatecount")])?;
    set(s, "Kernel/Quirks/ForceSecureBootScheme", true)?;
    set(s, "Kernel/Quirks/ProvideCurrentCpuInfo", true)?;
    set(s, "Kernel/Quirks/SetApfsTrimTimeout", 0)?;

    set(s, "Misc/Boot/HideAuxiliary", false)?;
    set(s, "Misc/Boot/PickerMode", "External")?;
    set(s, "Misc/Boot/PickerVariant", "Acidanthera\\GoldenGate")?;   // setup recognizes its look (screens.rs)
    set(s, "Misc/Boot/PollAppleHotKeys", true)?;
    set(s, "Misc/Security/AllowSetDefault", true)?;
    set(s, "Misc/Security/ScanPolicy", 0)?;
    set(s, "Misc/Security/SecureBootModel", "Disabled")?;
    set(s, "Misc/Security/Vault", "Optional")?;

    const APPLE: &str = "7C436110-AB2A-4BBB-A880-FE41995C9F82";
    let nvram = at(s, &format!("NVRAM/Add/{APPLE}"))?.as_dictionary_mut().ok_or("OpenCore's sample has no NVRAM values")?;
    nvram.retain(|key, _| !key.starts_with('#') && key != "prev-lang:kbd");   // setup answers macOS's language question
    nvram.insert("boot-args".into(), "keepsyms=1 tlbto_us=0 vti=9".into());
    let forget = at(s, &format!("NVRAM/Delete/{APPLE}"))?.as_array_mut().ok_or("OpenCore's sample deletes no NVRAM values")?;
    forget.push("csr-active-config".into());

    set(s, "PlatformInfo/Generic/SystemProductName", "iMac20,1")?;
    set(s, "PlatformInfo/Generic/SystemSerialNumber", identity.serial.as_str())?;
    set(s, "PlatformInfo/Generic/MLB", identity.board.as_str())?;
    set(s, "PlatformInfo/Generic/SystemUUID", identity.uuid.as_str())?;
    set(s, "PlatformInfo/Generic/ROM", data(&identity.mac))?;
    set(s, "PlatformInfo/Generic/ProcessorType", 0x0709)?;   // shown in About This Mac: Core i7

    set(s, "UEFI/APFS/MinDate", -1)?;
    set(s, "UEFI/APFS/MinVersion", -1)?;
    set(s, "UEFI/Audio/AudioDevice", "")?;
    set(s, "UEFI/Audio/AudioOutMask", -1)?;
    set(s, "UEFI/Audio/AudioSupport", true)?;
    set(s, "UEFI/Output/Resolution", "")?;
    let drivers = DRIVERS.iter().map(|name| entry(&[("Arguments", "".into()), ("Comment", "".into()), ("Enabled", true.into()), ("HideVerbose", false.into()),
        ("LoadEarly", false.into()), ("Path", (*name).into())])).collect::<Vec<_>>();
    set(s, "UEFI/Drivers", drivers)?;
    Ok(all)
}

/// OpenCore's sample table with the devices macOS's USB power management looks for. It puts one of them
/// into a PC's LPC bridge, which QEMU's tables don't name that way; here it goes into the PCI bus itself.
pub fn acpi_table(sample: &[u8]) -> Result<Vec<u8>, String> {
    let wrong = || "OpenCore's sample ACPI table isn't as expected".to_string();
    // \_SB.PCI0.LPCB, first declared as external (in an If (0) block), then opened as a scope (0x10) with a two-byte length.
    let bridge = b"\\/\x03_SB_PCI0LPCB";
    let places: Vec<usize> = sample.windows(bridge.len()).enumerate().filter(|(_, w)| w == bridge).map(|(i, _)| i).collect();
    let &[declared, scope] = places.as_slice() else { return Err(wrong()) };
    let (block, end) = (declared.saturating_sub(4), declared + bridge.len() + 2);
    let length = (sample[scope - 2] as usize & 0x0f) | (sample[scope - 1] as usize) << 4;
    if sample[block..block + 4] != [0xa0, 0x14, 0x00, 0x15] || sample[scope - 3] != 0x10 || scope - 2 + length != sample.len() || !(6..0x46).contains(&length) { return Err(wrong()); }
    let mut table = [&sample[..block], &sample[end..scope - 2], &[length as u8 - 6], b"\\._SB_PCI0", &sample[scope + bridge.len()..]].concat();
    let size = (table.len() as u32).to_le_bytes();
    table[4..8].copy_from_slice(&size);
    table[9] = 0;
    table[9] = table.iter().fold(0u8, |sum, b| sum.wrapping_sub(*b));
    Ok(table)
}

/// Which image a new VM starts from: setup's rules and macOS 27's (opencore.rs) expect a qcow2.
pub fn first_image(vm_dir: &Path) -> PathBuf { vm_dir.join("opencore.qcow2") }

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of OpenCore's Sample.plist that a new VM changes.
    const SAMPLE: &str = r##"<?xml version="1.0"?><plist version="1.0"><dict><key>#WARNING</key><string>x</string>
        <key>ACPI</key><dict><key>Add</key><array/><key>Delete</key><array/><key>Patch</key><array/></dict>
        <key>Booter</key><dict><key>MmioWhitelist</key><array/><key>Patch</key><array/><key>Quirks</key><dict><key>FixupAppleEfiImages</key><true/><key>SetupVirtualMap</key><true/></dict></dict>
        <key>DeviceProperties</key><dict><key>Add</key><dict/></dict>
        <key>Kernel</key><dict><key>Add</key><array><dict><key>BundlePath</key><string>Lilu.kext</string></dict></array><key>Block</key><array/><key>Force</key><array/><key>Patch</key><array/>
            <key>Emulate</key><dict><key>Cpuid1Data</key><data/><key>Cpuid1Mask</key><data/><key>DummyPowerManagement</key><false/></dict>
            <key>Quirks</key><dict><key>ForceSecureBootScheme</key><false/><key>ProvideCurrentCpuInfo</key><false/><key>SetApfsTrimTimeout</key><integer>-1</integer></dict></dict>
        <key>Misc</key><dict><key>BlessOverride</key><array/><key>Entries</key><array/><key>Tools</key><array/>
            <key>Boot</key><dict><key>HideAuxiliary</key><true/><key>PickerMode</key><string/><key>PickerVariant</key><string/><key>PollAppleHotKeys</key><false/><key>ShowPicker</key><true/></dict>
            <key>Security</key><dict><key>AllowSetDefault</key><false/><key>ScanPolicy</key><integer>1</integer><key>SecureBootModel</key><string/><key>Vault</key><string/></dict></dict>
        <key>NVRAM</key><dict><key>Add</key><dict><key>7C436110-AB2A-4BBB-A880-FE41995C9F82</key><dict><key>boot-args</key><string>-v</string><key>prev-lang:kbd</key><data/></dict></dict>
            <key>Delete</key><dict><key>7C436110-AB2A-4BBB-A880-FE41995C9F82</key><array/></dict></dict>
        <key>PlatformInfo</key><dict><key>Generic</key><dict><key>MLB</key><string/><key>ProcessorType</key><integer>0</integer><key>ROM</key><data/><key>SystemProductName</key><string/><key>SystemSerialNumber</key><string/><key>SystemUUID</key><string/></dict></dict>
        <key>UEFI</key><dict><key>APFS</key><dict><key>MinDate</key><integer>0</integer><key>MinVersion</key><integer>0</integer></dict><key>Audio</key><dict><key>AudioDevice</key><string/><key>AudioOutMask</key><integer>1</integer><key>AudioSupport</key><false/></dict>
            <key>Drivers</key><array/><key>Output</key><dict><key>Resolution</key><string/></dict><key>ReservedMemory</key><array/></dict></dict></plist>"##;

    #[test]
    fn moves_the_acpi_device() {
        // A header with 36 bytes, the declaration, another block, and the scope with 3 bytes in it.
        let mut sample = b"SSDT".to_vec();
        sample.resize(36, 0);
        sample.extend(b"\xa0\x14\x00\x15\\/\x03_SB_PCI0LPCB\x06\xffother\x10\x44\x01\\/\x03_SB_PCI0LPCBabc");
        let table = acpi_table(&sample).unwrap();
        assert_eq!(&table[36..], b"other\x10\x0e\\._SB_PCI0abc");
        assert_eq!((table[4] as usize, table.iter().fold(0u8, |sum, b| sum.wrapping_add(*b))), (table.len(), 0));
        assert!(acpi_table(&sample[..sample.len() - 1]).is_err() && acpi_table(b"").is_err());
    }

    #[test]
    fn changes_drivers_and_menu_but_not_the_mac() {
        let root = &std::env::temp_dir().join(format!("rwsm-boot-{}", std::process::id()));
        let _ = fs::remove_dir_all(root);
        let vm = root.join("vm");
        let kext = |name: &str, text: &str| {
            let folder = root.join("runtime\\rwsm-kext").join(name).join("Contents\\MacOS");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(name.trim_end_matches(".kext")), text).unwrap();
            fs::write(folder.join("..\\Info.plist"), "info").unwrap();
        };
        kext("RwsmGraphics.kext", "ours");
        kext("A.kext", "a");
        fs::create_dir_all(&vm).unwrap();
        let identity = Identity { serial: "SERIAL".into(), board: "BOARD".into(), uuid: "UUID".into(), mac: [1, 2, 3, 4, 5, 6] };
        let parts = Parts { files: vec![("EFI/OC/Drivers/OpenRuntime.efi".into(), vec![7; 5000])], sample: SAMPLE.into() };
        make(root, &vm.join("first.img"), &parts, &identity, graphics::GPU).unwrap();
        fs::write(vm.join("vm.toml"), "[q35]\nopencore = \"first.img\"\nopencore_format = \"raw\"\n").unwrap();

        let look = || {
            let toml = Toml::read(&vm).unwrap();
            let image = Image::open(&vm.join(toml.text("q35", "opencore").unwrap()), false).unwrap();
            let mut s = image.settings().unwrap();
            let kexts: Vec<String> = at(&mut s, "Kernel/Add").unwrap().as_array().unwrap().iter().filter_map(bundle).map(String::from).collect();
            let generic = at(&mut s, "PlatformInfo/Generic").unwrap().clone();
            assert_eq!(image.read("EFI/OC/Drivers/OpenRuntime.efi").unwrap(), vec![7; 5000]);
            (kexts.join(" "), at(&mut s, "Misc/Boot/ShowPicker").unwrap().as_boolean().unwrap(), image.read("EFI/OC/Kexts/A.kext/Contents/MacOS/A").ok(), generic)
        };
        let update = |graphics: &str, menu| update(root, &vm, &Toml::read(&vm).unwrap(), graphics, menu).unwrap();
        let (kexts, menu, a, mac) = look();
        assert_eq!((kexts.as_str(), menu, a), ("A.kext RwsmGraphics.kext", false, Some(b"a".to_vec())));
        assert_eq!(mac.as_dictionary().unwrap()["SystemSerialNumber"].as_string(), Some("SERIAL"));

        assert!(!update(graphics::GPU, None) && !vm.join("opencore.img").exists() && !vm.join("opencore.img.new").exists());
        assert!(update(graphics::COMPATIBLE, None));
        assert_eq!(look(), (String::new(), false, None, mac.clone()));
        assert!(update(graphics::COMPATIBLE, Some(true)) && vm.join("opencore.old.img").exists());
        assert_eq!(look(), (String::new(), true, None, mac.clone()));
        assert!(update(graphics::GPU, Some(false)));
        // Newer drivers with an update of RWSM.
        kext("A.kext", "a, newer");
        assert!(update(graphics::GPU, None) && !update(graphics::GPU, None));
        assert_eq!(look(), ("A.kext RwsmGraphics.kext".into(), false, Some(b"a, newer".to_vec()), mac.clone()));

        // An image of RWSM 0.2.9: its drivers for QEMU go, and ours comes.
        let image = Image::open(&vm.join("opencore.img"), true).unwrap();
        let mut s = image.settings().unwrap();
        let all = at(&mut s, "Kernel/Add").unwrap().as_array_mut().unwrap();
        all.clear();
        for name in super::super::OLD_KEXTS {
            all.push(entry(&[("BundlePath", name.into())]));
            image.write(&format!("{KEXTS}/{name}/Contents/Info.plist"), b"old").unwrap();
        }
        image.save(&s).unwrap();
        image.close().unwrap();
        let has = |name: &str| Image::open(&vm.join("opencore.img"), false).unwrap().0.root_dir().open_dir(&format!("{KEXTS}/{name}")).is_ok();
        assert!(super::super::OLD_KEXTS.iter().all(|k| has(k)));
        let ours = root.join("runtime\\rwsm-kext");
        fs::rename(&ours, root.join("away")).unwrap();
        assert!(update_drivers(root, &vm, &Toml::read(&vm).unwrap()).is_err() && has("Graft.kext"));   // it isn't there: the image stays
        fs::rename(root.join("away"), &ours).unwrap();
        assert!(update_drivers(root, &vm, &Toml::read(&vm).unwrap()).unwrap() && !update_drivers(root, &vm, &Toml::read(&vm).unwrap()).unwrap());
        assert_eq!(look(), ("A.kext RwsmGraphics.kext".into(), false, Some(b"a, newer".to_vec()), mac));
        assert!(!super::super::OLD_KEXTS.iter().any(|k| has(k)));
        assert!(vm.join("first.img").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
