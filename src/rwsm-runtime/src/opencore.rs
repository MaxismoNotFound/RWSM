//! Which macOS a runtime with both macOS 26 and 27 starts. Both are on the one disk; what differs is the
//! OpenCore image vm.toml names in [q35]: 27's hides 26's boot entry, 26's own starts 26. Used by Settings
//! ("Go back to macOS 26" and back) and for Recovery, which needs 26's image: 26's Recovery is the only one
//! on the disk, and under 27's configuration it stops on the verbose text screen.
//!
//! reims-ctl writes "opencore.img" (and "opencore.qcow2") itself when it updates the GPU drivers in the
//! image vm.toml names, and refuses to start a VM whose folder has an opencore.img that isn't that image.
//! So each system's image is kept under a name of its own while the other one runs: opencore-26.* and
//! opencore-27.* (.img raw, .qcow2 qcow2).
//!
//! The parked copy is complete before vm.toml names the other image, and vm.toml is replaced in one step:
//! a crash at any point leaves a vm.toml that names a whole image.
use crate::graphics::toml_text;
use std::fs;
use std::path::Path;

/// 26's image from before the macOS 27 build, kept for Recovery.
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

/// vm.toml naming this image with its format: a raw one opened as qcow2 (or the other way round) doesn't start.
fn with_image(toml: &str, image: &str) -> Option<String> {
    set_q35(&set_q35(toml, "opencore", image)?, "opencore_format", if is_raw(image) { "raw" } else { "qcow2" })
}

/// Whether a runtime that has macOS 27 starts 26 now.
pub fn starts_26(vm_dir: &Path) -> bool {
    let toml = vm_toml(vm_dir);
    let image = image(&toml);
    if image.starts_with("opencore-27") { return false; }
    image.starts_with("opencore-26") || vm_dir.join(ACTIVE_26).exists()   // reims-ctl renamed 26's image since
}

/// The kept image of a system ("26" or "27"). Raw first: reims-ctl only turns qcow2 into raw.
pub fn kept(vm_dir: &Path, system: &str) -> Option<String> {
    [format!("opencore-{system}.img"), format!("opencore-{system}.qcow2"), RECOVERY.into()].into_iter()
        .take(if system == "26" { 3 } else { 2 }).find(|name| vm_dir.join(name).exists())
}

/// A whole copy, replacing `to` in one step.
pub fn copy_whole(from: &Path, to: &Path) -> bool {
    let temp = to.with_added_extension("tmp");
    let done = fs::copy(from, &temp).is_ok() && fs::rename(&temp, to).is_ok();
    if !done { let _ = fs::remove_file(&temp); }
    done
}

/// Makes the runtime start macOS 26 or 27. macOS must be shut down.
pub fn switch(vm_dir: &Path, to26: bool) -> Result<(), String> {
    if starts_26(vm_dir) == to26 { return Ok(()); }
    let toml = vm_toml(vm_dir);
    let active = image(&toml);
    let (now, then) = if to26 { ("27", "26") } else { ("26", "27") };
    if active.is_empty() || active.contains(['\\', '/', ':']) || !vm_dir.join(active).exists() {
        return Err("RWSM couldn't read which start-up files macOS uses.".into());
    }
    let mut next = kept(vm_dir, then).ok_or_else(|| format!("macOS {then}'s start-up files aren't there."))?;
    if next == RECOVERY {   // stays as it is: reims-ctl may change the one that starts
        next = "opencore-26.qcow2".into();
        if !copy_whole(&vm_dir.join(RECOVERY), &vm_dir.join(&next)) { return Err("RWSM couldn't copy macOS 26's start-up files.".into()); }
    }
    let parked = format!("opencore-{now}.{}", if is_raw(active) { "img" } else { "qcow2" });
    if active != parked && !copy_whole(&vm_dir.join(active), &vm_dir.join(&parked)) {
        return Err(format!("RWSM couldn't keep a copy of macOS {now}'s start-up files."));
    }
    // An older raw image of this system would be taken before the qcow2 one just kept.
    let older = vm_dir.join(format!("opencore-{now}.img"));
    if !is_raw(&parked) && older.exists() && fs::rename(&older, older.with_extension("older")).is_err() {
        return Err("RWSM couldn't set an older start-up file aside.".into());
    }
    let text = with_image(&toml, &next).ok_or("RWSM couldn't change which macOS starts.")?;
    let temp = vm_dir.join("vm.toml.tmp");
    fs::write(&temp, text).and_then(|_| fs::rename(&temp, vm_dir.join("vm.toml"))).map_err(|_| "RWSM couldn't write the runtime's settings.")?;
    let marker = vm_dir.join(ACTIVE_26);
    let _ = if to26 { fs::write(marker, "26\n") } else { fs::remove_file(marker) };
    // Its copy is kept; reims-ctl wants no opencore.img here that vm.toml doesn't name.
    if active == "opencore.img" { let _ = fs::remove_file(vm_dir.join(active)); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_to_26_and_back() {
        let d = &std::env::temp_dir().join(format!("rwsm-oc-switch-{}", std::process::id()));
        let _ = fs::remove_dir_all(d);
        fs::create_dir_all(d).unwrap();
        let put = |name: &str, text: &str| fs::write(d.join(name), text).unwrap();
        let get = |name: &str| fs::read_to_string(d.join(name)).unwrap_or_else(|_| "none".into());
        let with = |file: &str, format: &str| format!("name = \"x\"\n[q35]\nopencore = \"{file}\"\nopencore_format = \"{format}\"\nfirmware_code = \"F\"\n[gpu]\nopencore = \"no\"\n");

        put("vm.toml", &with("opencore.img", "raw"));
        put("opencore.img", "27");
        assert!(switch(d, true).is_err());   // no 26 image: nothing changes
        assert_eq!((get("vm.toml"), get("opencore.img")), (with("opencore.img", "raw"), "27".into()));

        put(RECOVERY, "26");
        assert!(!starts_26(d));
        switch(d, true).unwrap();
        assert!(starts_26(d));
        assert_eq!((get("vm.toml"), get("opencore-26.qcow2")), (with("opencore-26.qcow2", "qcow2"), "26".into()));
        assert_eq!((get("opencore-27.img"), get("opencore.img")), ("27".into(), "none".into()));   // reims-ctl refuses a stray one
        assert_eq!(get(RECOVERY), "26");
        switch(d, true).unwrap();   // already there

        // reims-ctl merges drivers into a raw image of its own while 26 runs.
        put("opencore.img", "26+gpu");
        put("vm.toml", &with("opencore.img", "raw"));
        assert!(starts_26(d));
        switch(d, false).unwrap();
        assert!(!starts_26(d));
        assert_eq!((get("vm.toml"), get("opencore-26.img"), get("opencore.img")), (with("opencore-27.img", "raw"), "26+gpu".into(), "none".into()));
        switch(d, true).unwrap();
        assert_eq!(get("vm.toml"), with("opencore-26.img", "raw"));   // the newer one

        // 27 renewed whole, as qcow2: the older raw copy must not win.
        switch(d, false).unwrap();
        put("opencore.qcow2", "27new");
        put("vm.toml", &with("opencore.qcow2", "qcow2"));
        assert!(!starts_26(d));
        switch(d, true).unwrap();
        switch(d, false).unwrap();
        assert_eq!((get("vm.toml"), get("opencore-27.qcow2")), (with("opencore-27.qcow2", "qcow2"), "27new".into()));

        put("vm.toml", "[q35]\nopencore = \"opencore-27.qcow2\"\n");   // no format line: refuse, change nothing
        assert!(switch(d, true).is_err());
        assert_eq!(image(&get("vm.toml")), "opencore-27.qcow2");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn changes_only_its_own_line() {
        let toml = "name = \"rwsm-default\"\nopencore = \"top-level.qcow2\"\n\n[q35]\n  opencore = \"opencore.qcow2\"\nopencore_format = \"qcow2\"\n\n[extra_env]\nX = \"1\"\n";
        assert_eq!(image(toml), "opencore.qcow2");
        let recovery = set_q35(toml, "opencore", RECOVERY).unwrap();
        assert!(image(&recovery) == RECOVERY && recovery.contains("opencore = \"top-level.qcow2\""));
        assert_eq!(set_q35(&recovery, "opencore", "opencore.qcow2").unwrap(), toml);
        assert_eq!(with_image("[q35]\r\nopencore = \"a.qcow2\"\r\nopencore_format = \"qcow2\"\r\n", "b.img").unwrap(),
            "[q35]\r\nopencore = \"b.img\"\r\nopencore_format = \"raw\"\r\n");
        assert_eq!(set_q35("[gpu]\n", "opencore", "b"), None);
    }
}
