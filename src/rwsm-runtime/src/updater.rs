//! Updates of RWSM itself.
//!
//! Once a day, when the window opens and when Settings asks, this reads the newest release of github.com/MaxismoNotFound/RWSM.
//! Installing it downloads its RWSM-Setup-<version>.exe, checks the size and (when GitHub has one) the
//! SHA-256, and runs it silently over this installation. The installer replaces the programs only and
//! refuses while macOS runs; RWSM's window opens again afterwards.
use crate::win::{self, wide};
use crate::VERSION;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::*;
use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

const LATEST: &str = "https://api.github.com/repos/MaxismoNotFound/RWSM/releases/latest";
const DAY: u64 = 24 * 3600;

/// Compares versions such as "0.2.4" or "v0.10.1"; what follows a "-" or "+" doesn't count.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| {
        let numbers = v.split(['-', '+']).next().unwrap_or_default().split('.');
        let mut parts: Vec<u64> = numbers.map(|n| n.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(0)).collect();
        while parts.last() == Some(&0) { parts.pop(); }
        parts
    };
    parts(a).cmp(&parts(b))
}

struct Internet(*mut std::ffi::c_void);
impl Drop for Internet { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }

/// Downloads an https address, through redirects to other https ones, with Windows' proxy settings.
fn download(url: &str, to: &mut dyn Write, max_bytes: u64) -> Result<(), String> {
    let unreachable = "RWSM couldn't reach GitHub. Check the internet connection.";
    let (host, path) = url.strip_prefix("https://").and_then(|u| u.split_at_checked(u.find('/')?)).ok_or("Bad update address.")?;
    let open = |handle: *mut std::ffi::c_void| if handle.is_null() { Err(unreachable) } else { Ok(Internet(handle)) };
    unsafe {
        let session = open(WinHttpOpen(wide("RWSM-Updater").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 15_000, 30_000, 60_000);
        let server = open(WinHttpConnect(session.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let request = open(WinHttpOpenRequest(server.0, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE))?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const policy).cast(), 4);
        let headers = wide("Accept: application/vnd.github+json, application/octet-stream\r\n");
        if WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(unreachable.into());
        }
        let (mut status, mut size) = (0u32, 4);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut size, null_mut());
        match status {
            200 => {}
            404 => return Err("No RWSM release was found.".into()),
            _ => return Err(format!("GitHub answered with HTTP {status}.")),
        }
        let mut buffer = vec![0u8; 1 << 16];
        let mut total = 0;
        loop {
            let mut got = 0;
            if WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut got) == 0 { return Err("The download was interrupted.".into()); }
            if got == 0 { return Ok(()); }
            total += got as u64;
            if total > max_bytes { return Err("The update is larger than expected.".into()); }
            to.write_all(&buffer[..got as usize]).map_err(|e| format!("The update couldn't be saved: {e}"))?;
        }
    }
}

/// The SHA-256 of a file, in lowercase hexadecimal.
pub fn sha256(file: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(file)?;
    let mut buffer = vec![0; 1 << 20];
    let mut digest = [0u8; 32];
    unsafe {
        let mut hash = null_mut();
        if BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, null_mut(), 0, null(), 0, 0) != 0 { return Err(std::io::Error::other("SHA-256 isn't available")); }
        let read = loop {
            match file.read(&mut buffer) {
                Ok(0) => break Ok(()),
                Ok(n) => { BCryptHashData(hash, buffer.as_ptr(), n as u32, 0); }
                Err(e) => break Err(e),
            }
        };
        BCryptFinishHash(hash, digest.as_mut_ptr(), 32, 0);
        BCryptDestroyHash(hash);
        read?;
    }
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone, Default, PartialEq, Debug)]
struct Release { version: String, url: String, size: u64, sha256: String, notes: String }

/// The release in GitHub's answer, with its installer when it has one.
fn read_release(answer: &Value) -> Release {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let version = text(&answer["tag_name"]).trim_start_matches(['v', 'V']).to_string();
    let installer = answer["assets"].as_array().into_iter().flatten().find(|a| {
        let name = text(&a["name"]);
        name.starts_with("RWSM-Setup-") && name.ends_with(".exe") && text(&a["browser_download_url"]).starts_with("https://github.com/")
    });
    let notes = text(&answer["body"]).replace('\r', "").trim().to_string();
    let Some(a) = installer else { return Release { version, notes, ..Release::default() } };
    Release {
        version,
        notes,
        url: text(&a["browser_download_url"]),
        size: a["size"].as_u64().unwrap_or(0),
        sha256: text(&a["digest"]).strip_prefix("sha256:").unwrap_or_default().to_string(),
    }
}

#[derive(Default)]
struct State { release: Release, available: bool, checking: bool, installing: bool, automatic: bool, error: String, checked_at: u64, skipped: String }

pub struct Updater { config: PathBuf, state: Mutex<State> }

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

impl Updater {
    pub fn new(root: &Path) -> Arc<Updater> {
        let config = root.join("runtime\\config");
        let checked_at = fs::read_to_string(config.join("update-checked")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let skipped = fs::read_to_string(config.join("update-skipped")).unwrap_or_default().trim().to_string();
        let state = State { automatic: config.join("auto-update").exists(), checked_at, skipped, ..State::default() };
        Arc::new(Updater { config, state: Mutex::new(state) })
    }

    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    pub fn to_json(&self) -> Value {
        let s = self.state();
        json!({
            "current": VERSION, "latest": s.release.version, "available": s.available, "checking": s.checking, "installing": s.installing,
            "automatic": s.automatic, "checked_at": s.checked_at, "error": s.error,
            "notes": s.release.notes, "skipped": s.skipped == s.release.version,
        })
    }

    /// Installs updates by itself, when macOS is stopped.
    pub fn set_automatic(&self, on: bool) {
        let marker = self.config.join("auto-update");
        let _ = if on { fs::create_dir_all(&self.config).and_then(|_| fs::write(marker, "on\n")) } else { fs::remove_file(marker) };
        self.state().automatic = on;
    }

    /// This release isn't offered again, nor installed by itself. Settings still offers it.
    pub fn skip(&self, version: &str) -> Result<(), String> {
        let mut s = self.state();
        if version.is_empty() || version != s.release.version { return Err("That isn't the newest release.".into()); }
        fs::create_dir_all(&self.config).and_then(|_| fs::write(self.config.join("update-skipped"), format!("{version}\n")))
            .map_err(|e| format!("The choice couldn't be saved: {e}"))?;
        s.skipped = version.to_string();
        Ok(())
    }

    /// Looks for a new release, in the background.
    pub fn check(self: &Arc<Self>) {
        {
            let mut s = self.state();
            if s.checking { return; }
            s.checking = true;
            s.error.clear();
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let mut answer = Vec::new();
            let found = download(LATEST, &mut answer, 4 << 20)
                .and_then(|_| serde_json::from_slice(&answer).map_err(|_| "GitHub's answer couldn't be read.".to_string()))
                .map(|answer| read_release(&answer));
            // Taken only now: meanwhile the user may have changed a setting or started an install.
            let mut s = this.state();
            s.checking = false;
            s.checked_at = now();
            let _ = fs::write(this.config.join("update-checked"), format!("{}\n", s.checked_at));
            match found {
                Ok(release) => {
                    s.available = !release.url.is_empty() && compare_versions(&release.version, VERSION).is_gt();
                    s.release = release;
                }
                Err(e) => s.error = e,
            }
        });
    }

    /// The service calls this now and then: checks once a day, and installs when that is wanted.
    pub fn tick(self: &Arc<Self>, macos_stopped: bool) {
        let (busy, due, install) = {
            let s = self.state();
            (s.checking || s.installing, now().saturating_sub(s.checked_at) > DAY, s.available && s.automatic && macos_stopped && s.skipped != s.release.version)
        };
        if busy { return; }
        if due { self.check(); } else if install { let _ = self.install(); }
    }

    /// Downloads the update and starts it in a process of its own: the installer closes the service.
    /// macOS must be stopped already.
    pub fn install(&self) -> Result<(), String> {
        let release = {   // both the daily tick and the window's button can get here
            let mut s = self.state();
            if !s.available { return Err("RWSM is up to date.".into()); }
            if s.installing { return Err("The update is already being installed.".into()); }
            s.installing = true;
            s.error.clear();
            s.release.clone()
        };
        fetch_and_run(&release).inspect_err(|e| {
            let mut s = self.state();
            s.installing = false;
            s.error = e.clone();
        })
    }
}

fn fetch_and_run(release: &Release) -> Result<(), String> {
    let folder = std::env::temp_dir().join("RWSM-Update");
    let _ = fs::create_dir_all(&folder);
    let setup = folder.join(release.url.rsplit('/').next().unwrap_or_default());
    fetch(release, &setup).inspect_err(|_| { let _ = fs::remove_file(&setup); })?;
    let bin = win::exe_dir();
    let command = format!("/c \"\"{}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /UPGRADE=1 /DIR=\"{}\" & start \"\" \"{}\"\"",
        setup.display(), bin.parent().unwrap_or(&bin).display(), bin.join("RwsmManager.exe").display());
    let start = |flags| Command::new("cmd").raw_arg(&command).creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | flags).spawn();
    // Outside any job the service is in, or else it ends with it.
    start(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(0)).map(|_| ()).map_err(|_| "The update couldn't be started.".into())
}

fn fetch(release: &Release, setup: &Path) -> Result<(), String> {
    let mut file = fs::File::create(setup).map_err(|e| format!("The update couldn't be saved: {e}"))?;
    download(&release.url, &mut file, 1 << 31)?;
    if release.size > 0 && file.metadata().map_or(0, |m| m.len()) != release.size { return Err("The downloaded update is incomplete.".into()); }
    drop(file);
    if !release.sha256.is_empty() && !sha256(setup).is_ok_and(|hash| hash.eq_ignore_ascii_case(&release.sha256)) {
        return Err("The downloaded update didn't match its published checksum.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions() {
        use Ordering::*;
        for (a, b, order) in [("0.2.5", "0.2.4", Greater), ("v0.2.4", "0.2.4", Equal), ("0.10.0", "0.9.9", Greater), ("0.2", "0.2.1", Less), ("0.3.0-beta", "0.3.0", Equal), ("0.2.0", "0.2", Equal)] {
            assert_eq!(compare_versions(a, b), order, "{a} {b}");
        }
    }

    #[test]
    fn finds_the_installer() {
        let answer = json!({"tag_name": "v0.3.0", "assets": [
            {"name": "RWSM-0.3.0-win64.zip", "browser_download_url": "https://github.com/x/RWSM-0.3.0-win64.zip", "size": 1, "digest": "sha256:aa"},
            {"name": "RWSM-Setup-0.3.0.exe", "browser_download_url": "https://github.com/x/RWSM-Setup-0.3.0.exe", "size": 5, "digest": "sha256:bb"},
        ]});
        assert_eq!(read_release(&answer), Release { version: "0.3.0".into(), url: "https://github.com/x/RWSM-Setup-0.3.0.exe".into(), size: 5, sha256: "bb".into(), notes: String::new() });
        assert_eq!(read_release(&json!({"tag_name": "0.3.0", "body": "## New\r\n- a\r\n"})).notes, "## New\n- a");
        assert_eq!(read_release(&json!({"tag_name": "0.3.0", "assets": [{"name": "RWSM-Setup-0.3.0.exe", "browser_download_url": "http://elsewhere/x.exe"}]})).url, "");
        assert_eq!(read_release(&json!({"message": "Not Found"})), Release::default());
    }

    #[test]
    fn remembers_a_skipped_release() {
        let root = std::env::temp_dir().join(format!("rwsm-skip-{}", std::process::id()));
        let updater = Updater::new(&root);
        updater.state().release.version = "0.3.0".into();
        assert!(updater.skip("0.2.0").is_err() && updater.skip("").is_err());
        assert_eq!(updater.to_json()["skipped"], false);
        updater.skip("0.3.0").unwrap();
        let again = Updater::new(&root);
        again.state().release.version = "0.3.0".into();
        assert_eq!(again.to_json()["skipped"], true);
        again.state().release.version = "0.3.1".into();
        assert_eq!(again.to_json()["skipped"], false);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hashes_a_file() {
        let file = std::env::temp_dir().join(format!("rwsm-hash-{}", std::process::id()));
        fs::write(&file, "abc").unwrap();
        assert_eq!(sha256(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        fs::remove_file(file).unwrap();
    }
}
