//! Where RWSM keeps its runtime, apps and logs.
use crate::win;
use std::path::{Path, PathBuf};

/// The RWSM folder:
///   1. %RWSM_ROOT%
///   2. %LOCALAPPDATA%\RWSM\root.txt (written by older versions)
///   3. the program's folder, or one above it, that has src\rwsm-guest (a checkout or an installation)
///   4. %LOCALAPPDATA%\RWSM
fn resolve_root() -> PathBuf {
    if let Some(root) = std::env::var_os("RWSM_ROOT").filter(|r| !r.is_empty()) { return root.into(); }
    let local = std::env::var_os("LOCALAPPDATA").map(|l| Path::new(&l).join("RWSM"));
    if let Some(saved) = local.as_ref().and_then(|l| std::fs::read(l.join("root.txt")).ok()) {
        let line = saved.split(|&b| b == b'\n').next().unwrap_or_default().trim_ascii_end();
        if !line.is_empty() { return win::decode(line).into(); }
    }
    let exe = win::exe_dir();
    if let Some(root) = exe.ancestors().take(4).find(|p| p.join("src\\rwsm-guest").exists()) { return root.into(); }
    local.unwrap_or_else(|| "C:\\RWSM".into())
}

/// The RWSM folder, as it was when this program first asked.
pub fn root() -> &'static Path {
    static ROOT: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(resolve_root);
    &ROOT
}

/// What RWSM says when its programs were copied somewhere without the files that go with them.
pub const INCOMPLETE: &str = "This copy of RWSM is incomplete: files it needs are missing. Install RWSM with its setup program, or unpack the whole ZIP, not just its programs.";

/// The scripts that RWSM copies into macOS are there. Setting up macOS and adding apps need them.
pub fn has_scripts(root: &Path) -> bool {
    ["agent\\rwsm-install.sh", "provision\\rwsm-stage-installer.sh"].iter().all(|file| root.join("src\\rwsm-guest").join(file).exists())
}

/// All files that a release has besides its programs.
pub fn complete(root: &Path) -> bool { has_scripts(root) && crate::vm::kexts(root).is_ok() }

/// A file in runtime\config, where RWSM keeps what it knows between starts.
pub fn config(root: &Path, name: &str) -> PathBuf { root.join("runtime\\config").join(name) }

/// What such a JSON file holds; Null when it isn't there or isn't JSON.
pub fn saved(root: &Path, name: &str) -> serde_json::Value {
    std::fs::read(config(root, name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Setup drives the runtime itself while this file is there: nothing else may start or change it.
pub fn setup_running(root: &Path) -> bool { config(root, "setup-running").exists() }
