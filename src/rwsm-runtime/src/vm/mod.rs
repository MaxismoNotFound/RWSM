//! RWSM's own controller of the macOS VM: its settings (vm.toml), its boot image, its making and its
//! engine. The folder names are those of the tool that made the first runtimes, so that they keep working.
pub mod apple;
pub mod bootimage;
pub mod config;
pub mod create;
pub mod disk;
pub mod file;
pub mod frames;
pub mod image;
pub mod launch;
pub mod usbdk;

use std::fs;
use std::path::{Path, PathBuf};

pub fn dir(root: &Path, vm: &str) -> PathBuf { root.join("runtime\\reims-ctl\\vms").join(vm) }

/// Where the macOS installers RWSM downloads are.
pub fn installers(root: &Path) -> PathBuf { root.join("runtime\\reims-ctl\\installers") }

/// Moves what is left of a VM without its vm.toml aside, as one is only made in an empty folder. Nothing
/// is deleted: a disk in there can still hold someone's macOS. Gives back where it went, if there was
/// anything. Err: the folder isn't free.
pub fn set_aside(folder: &Path) -> Result<Option<PathBuf>, ()> {
    if folder.join("vm.toml").try_exists().map_err(drop)? { return Err(()); }
    if !folder.try_exists().map_err(drop)? { return Ok(None); }
    if fs::read_dir(folder).map_err(drop)?.next().is_none() { return Ok(None); }
    let to = (1..100).map(|i| {
        let mut name = folder.as_os_str().to_owned();
        name.push(format!(".old-{i}"));
        PathBuf::from(name)
    }).find(|p| p.try_exists().is_ok_and(|there| !there)).ok_or(())?;
    fs::rename(folder, &to).map_err(drop)?;
    Ok(Some(to))
}

/// Why the VM couldn't be made: what the user can do about it, and the details for the log.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Problem { Apple, GitHub, Connection, Full, Other }

#[derive(Debug)]
pub struct Failure { pub problem: Problem, pub detail: String }

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Failure {
        let full = matches!(e.kind(), std::io::ErrorKind::StorageFull);
        Failure { problem: if full { Problem::Full } else { Problem::Other }, detail: e.to_string() }
    }
}
impl From<String> for Failure { fn from(detail: String) -> Failure { Failure { problem: Problem::Other, detail } } }

/// The drivers that older versions put into the start image, for QEMU with reims-vgpu. They have to go.
pub const OLD_KEXTS: [&str; 3] = ["Graft.kext", "ReimsGraphics.kext", "RgfxGate.kext"];

/// The folder with RwsmGraphics.kext (src/rwsm-kext), with which macOS draws on the PC's GPU.
pub fn kexts(root: &Path) -> Result<PathBuf, String> {
    let folder = root.join("runtime\\rwsm-kext");
    if !folder.join("RwsmGraphics.kext\\Contents\\MacOS\\RwsmGraphics").exists() { return Err(format!("RWSM's extension for macOS isn't in {}", folder.display())); }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vm_without_its_file_can_be_made_again() {
        let base = std::env::temp_dir().join(format!("rwsm-vm-{}", std::process::id()));
        let vm = base.join("vms\\rwsm-default");
        assert_eq!(set_aside(&vm), Ok(None));   // no folder
        fs::create_dir_all(&vm).unwrap();
        assert_eq!(set_aside(&vm), Ok(None));   // an empty one
        for name in ["rwsm-default.old-1", "rwsm-default.old-2"] {
            fs::create_dir_all(&vm).unwrap();
            fs::write(vm.join("disk.qcow2"), name).unwrap();
            let kept = vm.with_file_name(name);
            assert_eq!(set_aside(&vm), Ok(Some(kept.clone())));
            assert!(!vm.exists());
            assert_eq!(fs::read_to_string(kept.join("disk.qcow2")).unwrap(), name);
        }
        fs::create_dir_all(&vm).unwrap();
        fs::write(vm.join("vm.toml"), "").unwrap();
        assert_eq!(set_aside(&vm), Err(()));
        fs::remove_dir_all(base).unwrap();
    }
}
