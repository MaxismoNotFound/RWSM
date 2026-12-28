//! reims-ctl, which makes, changes, starts and stops the VM; its list of VMs (vms.toml) and the small TOML
//! files it writes.
use crate::{child, log};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub fn vm_dir(root: &Path, vm: &str) -> PathBuf { root.join("runtime\\reims-ctl\\vms").join(vm) }

/// One of the programs of reims-ctl's QEMU.
pub fn qemu_tool(root: &Path, name: &str) -> PathBuf { root.join("runtime\\reims-ctl\\qemu\\current\\bin").join(name) }

pub fn command(root: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(root.join("cache\\cargo\\bin\\reims-ctl.exe"));
    c.args(args).current_dir(root).env("XDG_DATA_HOME", root.join("runtime")).env("XDG_CACHE_HOME", root.join("cache"));
    c
}

/// Runs reims-ctl to its end: what it wrote, as Err when it failed or didn't start.
pub fn run(root: &Path, args: &[&str]) -> Result<String, String> {
    if let ["start", vm, ..] = args { log::keep_previous_run(root, &vm_dir(root, vm)); }
    let (code, out) = child::output(&mut command(root, args), Duration::MAX).unwrap_or((-1, String::new()));
    let args = args.join(" ");
    log::append(root, "runtime.log", &format!("reims-ctl {args} -> {code}\n{out}"));
    if code == 0 { return Ok(out); }
    log::command_failure(root, "runtime", &args, code, &out);
    Err(out)
}

/// The text of the first `key = "value"` or `key = 'value'` in any table.
pub fn toml_string(toml: &str, key: &str) -> Option<String> {
    toml.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
        match value.chars().next()? {
            '"' => Some(value[1..value[1..].find('"')? + 1].replace("\\\\", "\\")),
            '\'' => Some(value[1..value[1..].find('\'')? + 1].to_string()),
            _ => None,
        }
    }).filter(|v| !v.is_empty())
}

/// This installation's own list. Older ones share reims-ctl's.
pub fn own_config(root: &Path) -> PathBuf { root.join("runtime\\config\\reims-ctl") }

/// New installations get a list under their own folder; its existence says so once the VM is there.
pub fn has_own_list(root: &Path) -> bool {
    own_config(root).is_dir() || root.join("runtime\\reims-ctl\\vms\\rwsm-default\\vm.toml").try_exists().is_ok_and(|there| !there)
}

fn same_path(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.into()).to_string_lossy().to_lowercase();
    plain(a) == plain(b)
}

fn lists(list: &str, vm: &str, folder: Option<&Path>) -> bool {
    list.split("[[vm]]").skip(1).any(|entry| {
        toml_string(entry, "name").as_deref() == Some(vm)
            && folder.is_none_or(|f| toml_string(entry, "dir").is_some_and(|d| same_path(Path::new(&d), f)))
    })
}

/// Adds a VM to this installation's list, unless one of that name is there.
pub fn register(root: &Path, vm: &str, folder: &Path) -> io::Result<()> {
    let config = own_config(root);
    fs::create_dir_all(&config)?;
    let file = config.join("vms.toml");
    if lists(&fs::read_to_string(&file).unwrap_or_default(), vm, None) { return Ok(()); }
    fs::OpenOptions::new().append(true).create(true).open(file)?
        .write_all(format!("[[vm]]\nname = \"{vm}\"\ndir = '{}'\n", folder.display()).as_bytes())
}

/// The list names this VM in this folder, and its vm.toml is gone: reims-ctl calls it broken and won't
/// create it again, which stopped setup at 2 % on every try. A VM in another folder, or on a
/// drive that isn't there, isn't this installation's to clear.
pub fn is_stale(list: &Path, vm: &str, folder: &Path) -> bool {
    folder.join("vm.toml").try_exists().is_ok_and(|there| !there)
        && folder.parent().is_some_and(Path::is_dir)
        && lists(&fs::read_to_string(list).unwrap_or_default(), vm, Some(folder))
}

/// Moves what is left of a VM without its vm.toml aside, as reims-ctl creates one only in an empty
/// folder. Nothing is deleted: a disk in there can still hold someone's macOS. Gives back where it
/// went, if there was anything. Err: the folder isn't free.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vm_without_its_file_can_be_made_again() {
        let base = std::env::temp_dir().join(format!("rwsm-reims-{}", std::process::id()));
        let (root, vm) = (base.join("app"), base.join("vms\\rwsm-default"));
        let list = base.join("vms.toml");
        assert!(has_own_list(&root));
        let old = root.join("runtime\\reims-ctl\\vms\\rwsm-default");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("vm.toml"), "").unwrap();
        assert!(!has_own_list(&root));
        register(&root, "rwsm-default", &old).unwrap();
        assert!(has_own_list(&root));
        let own = own_config(&root).join("vms.toml");
        let first = fs::read(&own).unwrap();
        register(&root, "rwsm-default", &vm).unwrap();
        assert_eq!(fs::read(&own).unwrap(), first);

        fs::create_dir_all(vm.parent().unwrap()).unwrap();
        let stale = |text: String, folder: &Path| { fs::write(&list, text).unwrap(); is_stale(&list, "rwsm-default", folder) };
        let dir = vm.display().to_string();
        assert!(!is_stale(&base.join("none.toml"), "rwsm-default", &vm));
        assert!(!stale("vm = []\n".into(), &vm));
        assert!(stale(format!("[[vm]]\nname = \"rwsm-default\"\ndir = '{dir}'\n"), &vm));
        assert!(stale(format!("[[vm]]\r\nname = \"other\"\r\ndir = 'X:\\other'\r\n\r\n[[vm]]\r\nname = \"rwsm-default\"\r\ndir = \"{}\"\r\n", dir.replace('\\', "\\\\")), &vm));
        assert!(!stale(format!("[[vm]]\nname = \"rwsm-default\"\ndir = 'X:\\elsewhere\\rwsm-default'\n[[vm]]\nname = \"other\"\ndir = '{dir}'\n"), &vm));
        assert!(!is_stale(&list, "rwsm-default", &base.join("gone\\vms\\rwsm-default")));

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
