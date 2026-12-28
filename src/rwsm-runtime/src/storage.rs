//! Where macOS is kept: RWSM's own folder, or links from there to a folder on another drive.
use crate::{host, paths, reims, win};
use std::fs;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_NO_ROOT_DIR};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Free space macOS needs, installer included.
pub const NEEDED: u64 = 59_700_000_000;
const SELECTED: &str = "runtime\\config\\storage-path.txt";
/// The folders that move, and their names in the chosen one.
const LINKS: [(&str, &str); 3] = [("runtime\\reims-ctl\\vms", "vms"), ("runtime\\reims-ctl\\installers", "installers"), ("cache\\tmp", "tmp")];

fn control(file: &fs::File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    let ok = unsafe { DeviceIoControl(file.as_raw_handle(), code, input.as_ptr().cast(), input.len() as u32, output.as_mut_ptr().cast(), output.len() as u32, &mut got, null_mut()) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(got as usize) }
}

/// Makes this empty folder a link to another one, also on another drive. Needs no admin rights.
fn link(folder: &Path, target: &Path) -> io::Result<()> {
    let target = std::path::absolute(target)?;
    let bytes = |s: String| win::wide(s).iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>();
    let (real, shown) = (bytes(format!("\\??\\{}", target.display())), bytes(target.display().to_string()));
    let sizes = [8 + real.len() + shown.len(), 0, 0, real.len() - 2, real.len(), shown.len() - 2];
    let mut data = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
    data.extend(sizes.iter().flat_map(|&n| (n as u16).to_le_bytes()));
    data.extend(real);
    data.extend(shown);
    let folder = fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(folder)?;
    control(&folder, FSCTL_SET_REPARSE_POINT, &data, &mut []).map(|_| ())
}

fn is_link(path: &Path) -> bool { fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) }
fn is_empty(folder: &Path) -> bool { fs::read_dir(folder).is_ok_and(|mut d| d.next().is_none()) }

/// A small file can be written, read back and removed here.
fn writable(folder: &Path) -> bool {
    let probe = folder.join(".rwsm-write-test");
    let kept = fs::write(&probe, "rwsm").is_ok() && fs::read(&probe).is_ok_and(|b| b == b"rwsm");
    fs::remove_file(probe).is_ok() && kept
}

fn drive_type(root: &Path) -> u32 { unsafe { GetDriveTypeW(win::wide(root).as_ptr()) } }
fn root_of(path: &Path) -> &Path { path.ancestors().last().unwrap_or(path) }
/// "C:\\Users" -> "C:"
pub fn drive_of(path: &Path) -> String { root_of(path).to_string_lossy().trim_end_matches('\\').to_string() }
fn on_network(path: &Path) -> bool { path.as_os_str().as_encoded_bytes().starts_with(b"\\\\") }
fn folded(path: &Path) -> PathBuf { std::path::absolute(path).unwrap_or_else(|_| path.into()).to_string_lossy().to_lowercase().into() }

/// The volume's format ("NTFS"), None when it can't be read.
fn format_of(volume: &[u16]) -> Option<String> {
    let mut name = [0; 261];
    let ok = unsafe { GetVolumeInformationW(volume.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), name.as_mut_ptr(), name.len() as u32) };
    (ok != 0).then(|| win::from_wide(&name))
}

/// macOS' disk outgrows FAT32's 4 GB, and QEMU's control sockets can't be made on exFAT or FAT32.
fn holds_macos(format: &str) -> bool { ["", "NTFS", "REFS"].contains(&format.to_ascii_uppercase().as_str()) }

/// The folder the user chose, or RWSM's own.
pub fn location(root: &Path) -> PathBuf {
    let text = fs::read(root.join(SELECTED)).unwrap_or_default();
    let line = text.split(|&b| b == b'\n').next().unwrap_or_default().trim_ascii_end();
    if line.is_empty() { root.join("runtime\\reims-ctl") } else { win::decode(line).into() }
}

fn format_problem(drive: &str, format: &str) -> Option<String> {
    (!holds_macos(format)).then(|| format!("RWSM's runtime folder is on {drive}, which is formatted {format}. macOS needs an NTFS drive: \
        on {format} its disk can't grow past 4 GB and its controls can't be set up. Move the RWSM folder to an \
        NTFS drive (C: is one), or choose an NTFS folder in Setup > Storage location, then try again."))
}

/// Where the volume with macOS on it is mounted ("C:\\"), and its format.
pub fn volume(root: &Path) -> Option<(String, String)> {
    let place = std::path::absolute(location(root)).ok()?;
    let place = place.ancestors().find(|p| p.exists())?;
    let mut volume = [0; 261];
    if unsafe { GetVolumePathNameW(win::wide(place).as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 { return None; }
    Some((win::from_wide(&volume), format_of(&volume)?))
}

/// What to tell the user when macOS can't be kept on this drive. Said before a 19.7 GB download.
pub fn drive_problem(root: &Path) -> Option<String> {
    let (volume, format) = volume(root)?;
    format_problem(volume.trim_end_matches('\\'), &format)
}

/// The same for a folder with a path that is too long: QEMU's control sockets are in RWSM's folder
/// wherever the storage is, and Windows takes 107 characters for them.
pub fn path_problem(root: &Path) -> Option<String> {
    let most = 107 - "\\runtime\\reims-ctl\\vms\\rwsm-default\\rwsm-cap.sock".len();
    let length = win::ansi(root).len();
    (length > most).then(|| format!("RWSM's folder has a path that is too long for macOS's controls: {} has {length} \
        characters, and {most} is the most that works. Move RWSM to a folder with a shorter path, then try again.", root.display()))
}

/// Keeps macOS in this folder from now on. Only before there is a VM or a download; nothing is moved.
pub fn select(root: &Path, folder: &Path) -> Result<(), String> {
    let target = std::path::absolute(folder).map_err(|e| e.to_string())?;
    if on_network(&target) || target.parent().is_none() { return Err("Choose a folder on a local drive, rather than a drive root or network share.".into()); }
    let sources = LINKS.map(|(source, _)| root.join(source));
    for source in &sources {
        if folded(&target).starts_with(folded(source)) { return Err("Choose a folder outside RWSM's current runtime and temporary folders.".into()); }
        if is_link(source) || source.exists() && !is_empty(source) {
            return Err("Choose the storage location before downloading or creating a runtime. Existing runtime files have been kept.".into());
        }
    }
    // Removable drives lost the folders and left RWSM unable to start.
    if drive_type(root_of(&target)) != DRIVE_FIXED { return Err("Choose a folder on an internal drive. Removable and network drives can't hold the macOS runtime.".into()); }
    if let Some(format) = format_of(&win::wide(root_of(&target))).filter(|f| !holds_macos(f)) {
        return Err(format!("Choose a folder on an NTFS drive. This drive is formatted {format}, which can't hold the macOS runtime's disk."));
    }
    let failed = || "RWSM could not use this folder. Choose a writable local folder on another drive. Existing runtime files have been kept.".to_string();
    fs::create_dir_all(&target).map_err(|_| failed())?;
    if !is_empty(&target) { return Err("Choose an empty folder for the new runtime.".into()); }
    if !writable(&target) { return Err("RWSM can't write to this folder. Choose a writable folder on an internal drive.".into()); }
    if host::disk_space(&target).ok_or_else(failed)?.0 < NEEDED { return Err("The selected drive needs about 59.7 GB of free space.".into()); }
    let link_all = || -> io::Result<()> {
        for (source, (_, name)) in sources.iter().zip(LINKS) {
            fs::create_dir_all(target.join(name))?;
            fs::create_dir_all(source)?;
            link(source, &target.join(name))?;
            // It must lead to a folder that keeps what is written through it.
            if !writable(source) { return Err(io::Error::other("the link doesn't work")); }
        }
        fs::create_dir_all(root.join("runtime\\config"))?;
        fs::write(root.join(SELECTED), format!("{}\n", target.display()))
    };
    link_all().map_err(|_| {
        // The links only, never what they lead to.
        for source in sources.iter().filter(|s| is_link(s)) { let _ = fs::remove_dir(source); }
        failed()
    })
}

/// The location isn't the selected one any more. The file stays under another name, for reports.
fn forget_selected(root: &Path) {
    let file = root.join(SELECTED);
    let _ = fs::rename(&file, file.with_extension(format!("txt.unused-{}", win::ticks())));
}

/// At startup, before anything uses them: a link whose folder is gone (drive removed, reformatted or
/// never kept it) gets it back, or else becomes an empty local folder. Gives back what to tell the user.
pub fn repair(root: &Path) -> Option<String> {
    let selected = location(root);
    let mut notice = None;
    let mut reset = false;
    for (i, (source, name)) in LINKS.iter().enumerate() {
        let source = root.join(source);
        if !is_link(&source) || source.exists() { continue; }
        // The drive itself isn't there (unplugged, or without a letter): macOS is back as soon as it
        // is. Replacing the link offered a new installation while the old one was a plug away.
        if let Ok(target) = fs::read_link(&source) {
            if drive_type(root_of(&target)) == DRIVE_NO_ROOT_DIR {
                if i == 0 {
                    notice = Some(format!("The drive {} that holds macOS isn't connected. Connect it and restart RWSM; nothing on it was changed.", drive_of(&target)));
                }
                continue;
            }
        }
        if selected != root.join("runtime\\reims-ctl") { let _ = fs::create_dir_all(selected.join(name)); }
        if source.exists() && writable(&source) { continue; }
        if fs::remove_dir(&source).is_err() { continue; }
        let _ = fs::create_dir_all(&source);
        reset = true;
    }
    if reset {
        forget_selected(root);
        notice = Some(format!("The storage location {} is no longer available, so RWSM went back to its default location. Choose another location on an \
            internal drive, or install there.", selected.display()));
    }
    notice
}

/// Back to RWSM's own folder, while there is no runtime or download. Removes only the links.
pub fn reset(root: &Path) -> Result<(), String> {
    let vms = root.join(LINKS[0].0);
    if vms.join("rwsm-default\\vm.toml").exists() || vms.exists() && !is_empty(&vms) {
        return Err("A macOS runtime already exists at this location. Its files have been kept.".into());
    }
    for source in LINKS.map(|(source, _)| root.join(source)).iter().filter(|s| is_link(s)) {
        fs::remove_dir(source).and_then(|_| fs::create_dir_all(source)).map_err(|_| "RWSM couldn't change its storage location.")?;
    }
    forget_selected(root);
    Ok(())
}

/// Setup > "Open an existing runtime…": uses a macOS that RWSM made before (moved from another
/// PC or drive, or a backup). `picked` is rwsm-default itself, the folder that holds it, a storage
/// location or a whole RWSM folder. It is linked, not moved, and its SSH key copied. Gives back its folder.
pub fn open_existing(root: &Path, picked: &Path) -> Result<PathBuf, String> {
    let start = std::path::absolute(picked).map_err(|e| e.to_string())?;
    if on_network(&start) { return Err("Choose a folder on a drive of this PC, not on a network share.".into()); }
    let above = |n: usize| start.ancestors().nth(n).map(PathBuf::from);
    // The runtime's folder, and the RWSM folder that has its key.
    let places = [
        (start.clone(), above(4)),                                        // ...\runtime\reims-ctl\vms\rwsm-default
        (start.join("rwsm-default"), above(3)),                            // ...\runtime\reims-ctl\vms
        (start.join("vms\\rwsm-default"), None),                           // a storage location
        (start.join("runtime\\reims-ctl\\vms\\rwsm-default"), above(0)),   // a whole RWSM folder
    ];
    let (vm, from) = places.into_iter().find(|(vm, _)| vm.file_name().is_some_and(|n| n == "rwsm-default") && vm.join("vm.toml").exists())
        .ok_or("No RWSM macOS runtime in this folder. Choose the folder that holds rwsm-default (with its vm.toml and disk.qcow2), \
            its RWSM-Runtime storage folder, or the whole RWSM folder it came from.")?;
    if drive_type(root_of(&vm)) != DRIVE_FIXED { return Err("Choose a runtime on an internal drive. Removable and network drives can't keep it reliably.".into()); }

    let toml = fs::read_to_string(vm.join("vm.toml")).unwrap_or_default();
    let disk = reims::toml_string(&toml, "disk").filter(|_| toml.contains("profile = \"q35-x86_64\""))
        .ok_or("This runtime's vm.toml isn't one RWSM made (no q35-x86_64 profile or disk).")?;
    if fs::metadata(vm.join(&disk)).map_or(0, |m| m.len()) < 2_000_000_000 {
        return Err(format!("This runtime's disk ({disk}) is missing or too small to hold macOS."));
    }
    if let Some(file) = ["opencore", "firmware_code", "firmware_vars"].iter().filter_map(|key| reims::toml_string(&toml, key)).find(|file| !vm.join(file).exists()) {
        return Err(format!("This runtime is incomplete: {file} is missing next to its vm.toml."));
    }

    let vms = root.join(LINKS[0].0);
    let here = vms.join("rwsm-default");
    if folded(&vm) == folded(&here) { return Err("That is this RWSM's own runtime folder.".into()); }
    if here.join("vm.toml").exists() || vms.exists() && !is_link(&vms) && !is_empty(&vms) {
        return Err("This RWSM already has a macOS runtime. Its files have been kept; uninstall macOS from Settings first to open another one.".into());
    }
    // Without its RWSM folder the key can still be this one's own, when both runtimes came from it.
    let keys = root.join("runtime\\config\\guest");
    let key_from = from.map(|f| f.join("runtime\\config\\guest")).into_iter().chain([vm.join("guest")]).find(|f| f.join("id_ed25519").exists());
    if key_from.is_none() && !keys.join("id_ed25519").exists() {
        return Err("RWSM can't find this runtime's SSH key (runtime\\config\\guest\\id_ed25519 in the RWSM folder it came from). \
            Choose that whole RWSM folder instead.".into());
    }

    if fs::symlink_metadata(&vms).is_ok() { fs::remove_dir(&vms).map_err(|_| "RWSM couldn't replace its runtime link.")?; }
    let linked = fs::create_dir_all(&vms).and_then(|_| link(&vms, vm.parent().unwrap_or(&vm)));
    if linked.is_err() || !here.join("vm.toml").exists() {
        let _ = fs::remove_dir(&vms);
        let _ = fs::create_dir_all(&vms);
        return Err("RWSM couldn't link this runtime. Its files have been kept.".into());
    }
    let finish = || -> io::Result<()> {
        fs::create_dir_all(&keys)?;
        if let Some(from) = key_from.filter(|f| fs::read(f.join("id_ed25519")).ok() != fs::read(keys.join("id_ed25519")).ok()) {
            let now = win::ticks();
            for file in ["id_ed25519", "id_ed25519.pub", "password"] {
                if keys.join(file).exists() { fs::rename(keys.join(file), keys.join(format!("{file}.before-open-{now}")))?; }
                if from.join(file).exists() { fs::copy(from.join(file), keys.join(file))?; }
            }
        }
        reims::register(root, "rwsm-default", &here)?;
        let config = root.join("runtime\\config");
        fs::write(config.join("runtime-ready.json"), "{\"runtime\":\"full\",\"vm\":\"rwsm-default\"}\n")?;
        fs::write(config.join("setup-cleaned"), "opened existing runtime\n")
    };
    finish().map_err(|_| "RWSM couldn't open this runtime. Its files have been kept.")?;
    Ok(vm)
}

/// What a drive ("C:") is: "nvme", "ssd", "hdd", "usb", or "" when Windows doesn't say. Installing macOS
/// and opening its apps is thousands of small reads and writes: 80 minutes on a USB stick or hard
/// disk for a step that takes 25 on NVMe.
pub fn drive_kind(drive: &str) -> &'static str {
    match drive_facts(drive) {
        ("", Some(false)) => "ssd",
        ("", Some(true)) => "hdd",
        (bus, _) => bus,
    }
}

/// "usb", "nvme" or "" for another connection, and whether it is a hard disk, when Windows says.
pub fn drive_facts(drive: &str) -> (&'static str, Option<bool>) {
    // No access rights, so this works without admin.
    let Ok(device) = fs::OpenOptions::new().access_mode(0).open(format!("\\\\.\\{drive}")) else { return ("", None) };
    let mut answer = [0u8; 1024];
    let mut ask = |property: i32| {
        let query = [property.to_le_bytes(), PropertyStandardQuery.to_le_bytes(), [0; 4]].concat();
        control(&device, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut answer).map(|n| answer[..n].to_vec()).unwrap_or_default()
    };
    let bus = ask(StorageDeviceProperty);
    let bus = bus.get(std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)..).and_then(|b| b.first_chunk()).map_or(0, |b| i32::from_le_bytes(*b));
    let bus = if [BusTypeUsb, BusTypeSd, BusTypeMmc].contains(&bus) { "usb" } else if bus == BusTypeNvme { "nvme" } else { "" };
    let spins = ask(StorageDeviceSeekPenaltyProperty).get(std::mem::offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)).map(|b| *b != 0);
    (bus, spins)
}

/// The drives with letters, as "C:", and their types.
pub fn drives() -> impl Iterator<Item = (String, u32)> {
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z').enumerate().filter(move |(i, _)| mask & 1 << i != 0).map(|(_, letter)| {
        (format!("{letter}:"), drive_type(Path::new(&format!("{letter}:\\"))))
    })
}

/// The fastest other internal drive with this much free space, its kind and what is free: NVMe
/// before SSD, then the most space.
pub fn faster_drive(current: &str, needed: u64) -> Option<(String, &'static str, u64)> {
    drives().filter(|(drive, kind)| *kind == DRIVE_FIXED && !drive.eq_ignore_ascii_case(current))
        .filter_map(|(drive, _)| {
            let free = host::disk_space(Path::new(&format!("{drive}\\")))?.0;
            Some((drive_kind(&drive), free, drive))
        })
        .filter(|(kind, free, _)| *free >= needed && ["nvme", "ssd"].contains(kind))
        .max_by_key(|(kind, free, _)| (*kind == "nvme", *free))
        .map(|(kind, free, drive)| (drive, kind, free))
}

/// RWSM's folder for temporary files, on the chosen drive.
pub fn temp_folder() -> PathBuf {
    let folder = paths::root().join(LINKS[2].0);
    let _ = fs::create_dir_all(&folder);
    folder
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let folder = std::env::temp_dir().join(format!("rwsm-storage-{name}-{}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            Folder(folder)
        }
    }
    // remove_dir_all takes a link itself and leaves what it leads to.
    impl Drop for Folder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    #[test]
    fn judges_drives_and_paths() {
        for format in ["NTFS", "ReFS", ""] { assert_eq!(format_problem("E:", format), None); }
        assert!(format_problem("E:", "exFAT").unwrap().contains("E:, which is formatted exFAT"));
        assert_eq!(drive_problem(&std::env::temp_dir()), None);
        assert_eq!(path_problem(Path::new(&format!("C:\\{}", "a".repeat(55)))), None);
        assert!(path_problem(Path::new(&format!("C:\\{}", "a".repeat(56)))).unwrap().contains("59 characters"));
        assert!(drives().any(|(drive, kind)| drive == "C:" && kind == DRIVE_FIXED));
        assert_ne!(drive_kind("C:"), "usb");
        assert_eq!(drive_kind("nothing"), "");
    }

    #[test]
    fn moves_files_and_never_loses_them() {
        let base = &Folder::new("select").0;
        let (root, target) = (base.join("app"), base.join("data with spaces č"));
        // Needs the space setup needs. CI's drives have it; skip where they don't.
        if host::disk_space(base).unwrap().0 < NEEDED { return; }
        select(&root, &target).unwrap();
        for (source, name) in LINKS {
            fs::write(root.join(source).join("test.txt"), name).unwrap();
            assert_eq!(fs::read_to_string(target.join(name).join("test.txt")).unwrap(), name);
        }
        assert_eq!(location(&root), target);
        assert_eq!(repair(&root), None);
        assert!(select(&root, &base.join("other")).is_err());
        assert!(reset(&root).is_err());
        assert!(target.join("vms\\test.txt").exists());

        let used = base.join("used");
        fs::create_dir_all(used.join(LINKS[0].0)).unwrap();
        fs::write(used.join(LINKS[0].0).join("existing.qcow2"), "").unwrap();
        assert!(select(&used, &base.join("refused")).is_err());
        assert!(used.join(LINKS[0].0).join("existing.qcow2").exists());
        assert!(select(&base.join("unsafe"), &base.join("unsafe\\cache\\tmp\\child")).is_err());

        // The folder is gone and only partly comes back.
        let (lost_root, lost) = (base.join("lost-app"), base.join("lost"));
        select(&lost_root, &lost).unwrap();
        fs::rename(&lost, base.join("elsewhere")).unwrap();
        fs::create_dir_all(&lost).unwrap();
        fs::write(lost.join("vms"), "in the way").unwrap();
        assert!(repair(&lost_root).unwrap().contains("no longer available"));
        for (source, _) in LINKS { assert!(lost_root.join(source).is_dir()); }
        assert!(!is_link(&lost_root.join(LINKS[0].0)) && is_link(&lost_root.join(LINKS[1].0)));
        assert!(!lost_root.join(SELECTED).exists() && base.join("elsewhere").exists());
        reset(&lost_root).unwrap();
        for (source, _) in LINKS { assert!(!is_link(&lost_root.join(source))); }
    }

    #[test]
    fn an_unplugged_drive_keeps_its_link() {
        let base = &Folder::new("unplugged").0;
        let Some(letter) = ('H'..='Z').rev().map(|c| format!("{c}:")).find(|d| drive_type(Path::new(&format!("{d}\\"))) == DRIVE_NO_ROOT_DIR) else { return };
        let vms = base.join("app").join(LINKS[0].0);
        fs::create_dir_all(&vms).unwrap();
        fs::create_dir_all(base.join("stand-in\\RWSM\\vms")).unwrap();
        let subst = |args: &[&std::ffi::OsStr]| assert!(Command::new("subst").arg(&letter).args(args).status().unwrap().success());
        subst(&[base.join("stand-in").as_os_str()]);
        let linked = link(&vms, Path::new(&format!("{letter}\\RWSM\\vms")));
        subst(&["/d".as_ref()]);
        linked.unwrap();
        assert!(repair(&base.join("app")).unwrap().contains(&format!("{letter} that holds macOS isn't connected")));
        assert!(is_link(&vms) && !vms.exists());
    }

    #[test]
    fn opens_a_runtime_made_before() {
        let base = &Folder::new("open").0;
        let old = base.join("old");
        let vm = old.join("runtime\\reims-ctl\\vms\\rwsm-default");
        fs::create_dir_all(&vm).unwrap();
        fs::create_dir_all(old.join("runtime\\config\\guest")).unwrap();
        fs::write(vm.join("vm.toml"), "name = \"rwsm-default\"\nprofile = \"q35-x86_64\"\ndisk = \"disk.qcow2\"\n[q35]\nopencore = \"opencore.qcow2\"\n").unwrap();
        let disk = fs::File::create(vm.join("disk.qcow2")).unwrap();
        control(&disk, FSCTL_SET_SPARSE, &[], &mut []).unwrap();
        disk.set_len(2_100_000_000).unwrap();
        fs::write(old.join("runtime\\config\\guest\\id_ed25519"), "old key").unwrap();
        // From any of the folders a user may pick.
        for (i, picked) in [&old, &old.join("runtime\\reims-ctl\\vms"), &vm].into_iter().enumerate() {
            let new = base.join(format!("new{i}"));
            assert!(open_existing(&new, &base.join("nothing")).unwrap_err().contains("No RWSM macOS runtime"));
            if i == 0 {
                assert!(open_existing(&new, picked).unwrap_err().contains("opencore.qcow2 is missing"));
                fs::write(vm.join("opencore.qcow2"), "").unwrap();
            }
            assert_eq!(open_existing(&new, picked).unwrap(), vm);
            assert!(new.join("runtime\\reims-ctl\\vms\\rwsm-default\\vm.toml").exists() && new.join("runtime\\config\\runtime-ready.json").exists());
            assert_eq!(fs::read_to_string(new.join("runtime\\config\\guest\\id_ed25519")).unwrap(), "old key");
            assert!(open_existing(&new, picked).unwrap_err().contains("already has"));
            fs::remove_dir(new.join("runtime\\reims-ctl\\vms")).unwrap();
        }
        assert!(vm.join("disk.qcow2").exists());
    }
}
