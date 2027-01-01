//! Adding Mac apps: copies a .dmg, .pkg, .zip or .app into macOS, has it installed there, and gives each
//! app an icon, a place in RWSM's list and shortcuts in Windows. One at a time, in the background.
use crate::apps::{safe_bundle_id, App, Arch, Registry};
use crate::runtime::{Runtime, State};
use crate::streamer::Streamer;
use crate::{child, guest, i18n, shell, ssh, win};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO};

const INBOX: &str = "Library/Caches/RWSM/inbox";
const SCRIPT: &str = "Library/Caches/RWSM/rwsm-install.sh";
const ICONS: &str = "~/Library/Caches/RWSM/icons";
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Job { number: u64, running: bool, ok: bool, percent: u32, stage: String, error: String, file: String, opens: bool, apps: Vec<(String, String)> }

/// An app that ships with macOS, by its path there, or a file or folder in Windows.
enum Source { Builtin(String), File(PathBuf) }

impl Source {
    fn name(&self) -> String {
        match self {
            Source::Builtin(path) => guest::app_name(path).into(),
            Source::File(path) => path.file_name().unwrap_or_default().to_string_lossy().into(),
        }
    }
}

pub struct Installer { root: PathBuf, runtime: Arc<Runtime>, streamer: Arc<Streamer>, apps: Arc<Mutex<Registry>>, busy: AtomicBool, job: Mutex<Job> }

/// An app the user brought in, not one that is part of macOS: from a file, or found in /Applications
/// (the App Store, an installer inside macOS).
fn external(source: &Source) -> bool {
    match source {
        Source::File(_) => true,
        Source::Builtin(path) => path.starts_with("/Applications/") && path != "/Applications/Safari.app",
    }
}

/// On a thread of its own: the install is done, and the answer can take its time.
fn offer_desktop_shortcuts(apps: Vec<App>) {
    std::thread::spawn(move || {
        i18n::use_users_language();
        let names = apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
        let question = win::wide(i18n::tr(&format!("Add a desktop shortcut for {names}?")));
        let style = MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST;
        if unsafe { MessageBoxW(std::ptr::null_mut(), question.as_ptr(), win::wide("RWSM").as_ptr(), style) } != IDYES { return; }
        for app in apps { shell::create_shortcuts(&app.name, &app.id, true); }
    });
}

/// Safe in a shell command; keeps endings like .tar.gz.
fn remote_name(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    if safe.is_empty() { "package".into() } else { safe }
}

/// What rwsm-install.sh reports.
#[derive(PartialEq, Debug)]
enum Line<'a> { Stage(&'a str), Error(&'a str), App { id: &'a str, name: &'a str, version: &'a str, path: &'a str, icon: &'a str } }

fn read_line(line: &str) -> Option<Line<'_>> {
    let line = line.trim_end_matches('\r');
    let (kind, rest) = line.split_once(' ')?;
    match kind {
        "STAGE" => Some(Line::Stage(rest)),
        "ERROR" => Some(Line::Error(rest)),
        "APP" => match rest.split('\t').collect::<Vec<_>>()[..] {
            [id, name, version, path, icon, ..] if safe_bundle_id(id) => Some(Line::App { id, name, version, path, icon }),
            _ => None,
        },
        _ => None,
    }
}

impl Installer {
    pub fn new(root: &Path, runtime: Arc<Runtime>, streamer: Arc<Streamer>, apps: Arc<Mutex<Registry>>) -> Arc<Installer> {
        Arc::new(Installer { root: root.into(), runtime, streamer, apps, busy: false.into(), job: Mutex::default() })
    }

    pub fn busy(&self) -> bool { self.busy.load(Relaxed) }
    fn job(&self) -> MutexGuard<'_, Job> { self.job.lock().unwrap_or_else(|e| e.into_inner()) }

    pub fn to_json(&self) -> Value {
        let j = self.job();
        json!({
            "job": j.number, "running": j.running, "done": j.number != 0 && !j.running, "ok": j.ok, "percent": j.percent, "stage": j.stage,
            "error": j.error, "file": j.file, "opens": j.opens, "apps": j.apps.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Value>(),
        })
    }

    /// Installs a file as Explorer copies its path. The job's number, None while another one runs.
    pub fn install(self: &Arc<Self>, path: &str, open: bool) -> Option<u64> { self.start(Source::File(path.trim_matches(['"', ' ', '\r', '\n']).into()), open) }

    /// Adds an app that is in macOS already.
    pub fn add_builtin(self: &Arc<Self>, path: &str, open: bool) -> Option<u64> {
        if !guest::is_app_path(path) { return None; }
        self.start(Source::Builtin(path.into()), open)
    }

    fn start(self: &Arc<Self>, source: Source, open: bool) -> Option<u64> {
        if self.busy.swap(true, Relaxed) { return None; }
        let number = {
            let mut j = self.job();
            *j = Job { number: j.number + 1, running: true, file: source.name(), stage: "Getting ready".into(), opens: open, ..Default::default() };
            j.number
        };
        let me = self.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.run(&source, open)))
                .unwrap_or_else(|_| Err("RWSM ran into a problem of its own. Save a diagnostic report in Settings.".into()));
            {
                let mut j = me.job();
                j.running = false;
                match result {
                    Ok(stage) => (j.ok, j.percent, j.stage) = (true, 100, stage),
                    Err(why) => j.error = why,
                }
            }
            me.busy.store(false, Relaxed);
        });
        Some(number)
    }

    fn set(&self, percent: u32, stage: &str) { let mut j = self.job(); (j.percent, j.stage) = (percent, stage.into()); }

    /// The last stage, when it worked.
    fn run(&self, source: &Source, open: bool) -> Result<String, String> {
        if matches!(source, Source::File(path) if !path.exists()) { return Err("That file couldn't be found. It may have been moved.".into()); }
        if !crate::paths::has_scripts(&self.root) { return Err(crate::paths::INCOMPLETE.into()); }
        self.set(5, "Starting the macOS runtime");
        self.wake()?;
        ssh::exec(&self.root, &format!("mkdir -p ~/{INBOX} {ICONS}"), Duration::from_secs(20));
        if !ssh::copy_in(&self.root, &self.root.join("src\\rwsm-guest\\agent\\rwsm-install.sh"), SCRIPT) {
            return Err("The installer couldn't be copied into the macOS runtime.".into());
        }
        let command = match source {
            Source::Builtin(path) => {
                self.set(45, &format!("Adding {}", source.name()));
                format!("zsh ~/{SCRIPT} --builtin {} {ICONS}", guest::shell_quote(path))
            }
            Source::File(path) => {
                self.set(20, &format!("Copying {}", source.name()));
                let there = format!("{INBOX}/{}", self.copy(path)?);
                self.set(45, "Installing");
                format!("zsh ~/{SCRIPT} ~/{there} {ICONS}; rc=$?; rm -f ~/{there}; exit $rc")
            }
        };
        let found = self.install_in_macos(&command).map_err(|why| match source {
            Source::Builtin(_) => format!("Couldn't add {}: {why}.", source.name()),
            Source::File(path) => format!("Couldn't install {}: {why}.", path.file_stem().unwrap_or_default().to_string_lossy()),
        })?;
        self.set(85, "Adding to the Start menu");
        let (external, choice) = (external(source), shell::desktop_choice());
        for (app, icon) in &found { self.add(app, icon, external && choice == "always"); }
        if external && choice == "ask" {
            let without: Vec<App> = found.iter().map(|(app, _)| app.clone()).filter(|app| !shell::on_desktop(&app.name, &app.id)).collect();
            if !without.is_empty() { offer_desktop_shortcuts(without); }
        }
        let first = &found[0].0;
        self.job().apps = found.iter().map(|(app, _)| (app.id.clone(), app.name.clone())).collect();
        if open {
            self.set(95, &format!("Opening {}", first.name));
            let _ = self.streamer.launch_app(&first.id, &first.bundle_path);
        }
        Ok(match (found.len(), source) {
            (1, Source::Builtin(_)) => format!("{} is ready", first.name),
            (1, _) => format!("{} is installed", first.name),
            (n, _) => format!("{n} apps installed"),
        })
    }

    fn wake(&self) -> Result<(), String> {
        let was_running = self.runtime.status().state == State::Running;
        self.runtime.ensure_running().map_err(|e| format!("The macOS runtime couldn't start: {e}"))?;
        if !was_running || !self.streamer.watching() { self.streamer.kick(); }
        for _ in 0..120 {
            if ssh::ok(&self.root, "true", Duration::from_secs(15)) { return Ok(()); }
            std::thread::sleep(Duration::from_secs(2));
        }
        Err("The macOS runtime didn't respond. Try again in a minute.".into())
    }

    /// Copies it into macOS's inbox and gives back its name there. A folder (an .app) goes as one file.
    fn copy(&self, path: &Path) -> Result<String, String> {
        let name = remote_name(&path.file_name().unwrap_or_default().to_string_lossy());
        const FAILED: &str = "The file couldn't be copied into the macOS runtime.";
        if !path.is_dir() { return if ssh::copy_in(&self.root, path, &format!("{INBOX}/{name}")) { Ok(name) } else { Err(FAILED.into()) }; }
        let name = format!("{name}.tar");
        let folder = self.root.join("cache\\tmp\\rwsm-import");
        let _ = fs::create_dir_all(&folder);
        let pack = folder.join(format!("rwsm-pack-{}.tar", win::ticks()));
        let mut tar = Command::new("C:\\Windows\\System32\\tar.exe");
        tar.arg("-cf").arg(&pack).arg("-C").arg(path.parent().unwrap_or(path)).arg(path.file_name().unwrap_or_default());
        let packed = child::status(&mut tar, 10 * MINUTE) == Some(0);
        let copied = packed && ssh::copy_in(&self.root, &pack, &format!("{INBOX}/{name}"));
        let _ = fs::remove_file(&pack);
        if !packed { return Err("The app folder couldn't be packed for copying.".into()); }
        if copied { Ok(name) } else { Err(FAILED.into()) }
    }

    /// The apps it installed, each with its icon's path in macOS. At least one.
    fn install_in_macos(&self, command: &str) -> Result<Vec<(App, String)>, String> {
        let (mut found, mut error) = (Vec::new(), String::new());
        let mut unread = Vec::new();
        let mut read = |bytes: &[u8]| match read_line(&String::from_utf8_lossy(bytes)) {
            Some(Line::Stage(text)) => self.set(60, text),
            Some(Line::Error(text)) => error = text.into(),
            Some(Line::App { id, name, version, path, icon }) => found.push((App {
                id: id.into(), name: name.into(), version: version.into(), bundle_path: path.into(), executable_path: path.into(),
                arch: Arch::Universal, ..Default::default()
            }, icon.to_string())),
            None => {}
        };
        let mut ssh = ssh::session(&self.root).ok_or("RWSM can't sign in to macOS")?;
        ssh.arg(command);
        ssh::touch();
        // Xcode takes long: unpacking a .xip and its first-launch setup.
        let code = child::stream(&mut ssh, 120 * MINUTE, &mut |chunk| {
            ssh::touch();
            unread.extend_from_slice(chunk);
            while let Some(end) = unread.iter().position(|&b| b == b'\n') {
                read(&unread[..end]);
                unread.drain(..=end);
            }
        });
        read(&unread);
        ssh::touch();
        if code == Some(0) && !found.is_empty() { return Ok(found); }
        Err(if error.is_empty() { "the installer stopped unexpectedly".into() } else { error })
    }

    fn add(&self, app: &App, icon: &str, on_desktop: bool) {
        let ico = shell::icon_file(&app.id);
        let png = ico.with_extension("png");
        if let Some(folder) = ico.parent() { let _ = fs::create_dir_all(folder); }
        if ssh::copy_out(&self.root, icon, &png) {
            let own = fs::read(&png).unwrap_or_default();
            let drawn = fs::read(shell::system_icon(&app.id)).unwrap_or_default();
            let best = if own.len() < shell::PLACEHOLDER && drawn.len() >= shell::PLACEHOLDER { &drawn } else { &own };
            if shell::whole_png(best) { let _ = shell::png_to_ico(best, &ico); }
        }
        {
            let mut apps = self.apps.lock().unwrap_or_else(|e| e.into_inner());
            apps.upsert(app.clone());
            let _ = apps.save();
        }
        shell::create_shortcuts(&app.name, &app.id, on_desktop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_in_macos() {
        for (name, want) in [("App 1.2 (x).tar.gz", "App_1.2__x_.tar.gz"), ("微信;$(rm).dmg", "_____rm_.dmg"), ("", "package")] { assert_eq!(remote_name(name), want); }
    }

    #[test]
    fn only_apps_brought_in_are_offered_a_desktop_shortcut() {
        let builtin = |path: &str| external(&Source::Builtin(path.into()));
        assert!(external(&Source::File("C:\\a.dmg".into())) && builtin("/Applications/Xcode.app"));
        assert!(!builtin("/Applications/Safari.app") && !builtin("/System/Applications/Notes.app"));
    }

    #[test]
    fn reads_the_scripts_lines() {
        assert_eq!(read_line("STAGE Copying Discord\r"), Some(Line::Stage("Copying Discord")));
        assert_eq!(read_line("ERROR it is damaged"), Some(Line::Error("it is damaged")));
        assert_eq!(read_line("APP com.a.b\tB\t1.0\t/Applications/B.app\t/x/b.png"),
            Some(Line::App { id: "com.a.b", name: "B", version: "1.0", path: "/Applications/B.app", icon: "/x/b.png" }));
        for no in ["APP ../../x\tB\t1\t/A\t/b", "APP com.a.b\tB", "installer: done", ""] { assert_eq!(read_line(no), None, "{no}"); }
    }
}
