//! The OpenCore image that vm.toml names in [q35], from which the VM starts (vm/bootimage.rs changes it).
//!
//! RWSM up to 0.2.9 could build macOS 27 next to 26 for QEMU and switched between them with one image for each.
//! The files of such a runtime are only recognised here, so that nothing else is started on it.
use crate::graphics::toml_text;
use std::fs;
use std::path::Path;

/// 26's image from before macOS 27 was built.
pub const RECOVERY: &str = "opencore-recovery.qcow2";
/// In the VM's folder while a runtime that has 27 starts 26.
const ACTIVE_26: &str = "macos26-active";

pub fn vm_toml(vm_dir: &Path) -> String { fs::read_to_string(vm_dir.join("vm.toml")).unwrap_or_default() }

/// The image vm.toml names, or "".
pub fn image(toml: &str) -> &str { toml_text(toml, "q35", "opencore").unwrap_or_default() }

pub fn is_raw(image: &str) -> bool { image.ends_with(".img") }

/// vm.toml with a text in [q35] changed; None when it has no such line.
pub fn set_q35(toml: &str, key: &str, value: &str) -> Option<String> {
    let (mut in_q35, mut done) = (false, false);
    let out = toml.split_inclusive('\n').map(|line| {
        let text = line.trim();
        if text.starts_with('[') { in_q35 = text.starts_with("[q35]"); }
        if !in_q35 || done || text.split_once('=').is_none_or(|(k, _)| k.trim() != key) { return line.to_string(); }
        done = true;
        let body = line.trim_end_matches(['\r', '\n']);
        format!("{}{key} = \"{value}\"{}", &body[..body.len() - body.trim_start().len()], &line[body.len()..])
    }).collect();
    done.then_some(out)
}

/// Whether a runtime that has macOS 27 starts 26 now.
pub fn starts_26(vm_dir: &Path) -> bool {
    let toml = vm_toml(vm_dir);
    let image = image(&toml);
    if image.starts_with("opencore-27") { return false; }
    image.starts_with("opencore-26") || vm_dir.join(ACTIVE_26).exists()   // a driver update renamed 26's image since
}

/// A whole copy, replacing `to` in one step.
pub fn copy_whole(from: &Path, to: &Path) -> bool {
    let temp = to.with_added_extension("tmp");
    let done = fs::copy(from, &temp).is_ok() && fs::rename(&temp, to).is_ok();
    if !done { let _ = fs::remove_file(&temp); }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_its_own_line() {
        let toml = "name = \"rwsm-default\"\nopencore = \"top-level.qcow2\"\n\n[q35]\n  opencore = \"opencore.qcow2\"\nopencore_format = \"qcow2\"\n\n[extra_env]\nX = \"1\"\n";
        assert_eq!(image(toml), "opencore.qcow2");
        let recovery = set_q35(toml, "opencore", RECOVERY).unwrap();
        assert!(image(&recovery) == RECOVERY && recovery.contains("opencore = \"top-level.qcow2\""));
        assert_eq!(set_q35(&recovery, "opencore", "opencore.qcow2").unwrap(), toml);
        assert_eq!(set_q35("[gpu]\n", "opencore", "b"), None);
    }
}
