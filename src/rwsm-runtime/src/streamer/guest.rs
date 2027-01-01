//! What the service does inside macOS besides showing its windows: opening apps and files, the Windows
//! drives, icons, and tidying up after setup.
use super::*;
use crate::{child, guest::shell_quote, log, shell, timezone};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::Instant;
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads};

/// The lines a program writes, without their ends.
pub(super) fn lines(from: impl Read + Send + 'static) -> Receiver<String> {
    let (send, lines) = channel();
    std::thread::spawn(move || {
        let (mut from, mut line) = (BufReader::new(from), Vec::new());
        while from.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if send.send(String::from_utf8_lossy(line.trim_ascii_end()).into_owned()).is_err() { return; }
            line.clear();
        }
    });
    lines
}

/// A shell in macOS kept open, so that a command takes milliseconds and not a new SSH connection's second.
pub(super) struct Shell { ssh: Child, input: ChildStdin, output: Receiver<String> }

const DONE: &str = "__RWSM_RC__ ";

impl Shell {
    fn open(root: &Path) -> Option<Shell> {
        let mut ssh = crate::ssh::session(root)?;
        ssh.arg("exec /bin/zsh -s 2>&1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut ssh = child::spawn(&mut ssh).ok()?;
        Some(Shell { input: ssh.stdin.take()?, output: lines(ssh.stdout.take()?), ssh })
    }

    /// The exit code and what the command wrote. Err: the shell has ended (Disconnected), or is stuck.
    fn run(&mut self, command: &str, timeout: Duration) -> Result<(i32, String), RecvTimeoutError> {
        writeln!(self.input, "{command} 2>&1; echo \"{DONE}$?\"").map_err(|_| RecvTimeoutError::Disconnected)?;
        let (end, mut text) = (Instant::now() + timeout, String::new());
        loop {
            let line = self.output.recv_timeout(end.saturating_duration_since(Instant::now()))?;
            if let Some((rest, code)) = line.split_once(DONE) { return Ok((code.trim().parse().unwrap_or(-1), text + rest)); }
            text += &line;
            text.push('\n');
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) { let _ = self.ssh.kill().and_then(|_| self.ssh.wait()); }
}

/// Opens an app for the user signed in on macOS's screen, by its id, path or name.
fn open_command(app: &str) -> String {
    let by = if app.contains('/') { "" } else if app.contains('.') { "-b " } else { "-a " };
    format!("{OPEN}{by}{}", shell_quote(app))
}
const OPEN: &str = r#"sudo -n /bin/launchctl asuser $(id -u) /usr/bin/sudo -n -u "$(id -un)" /usr/bin/open "#;

fn launch_command(app: &str, bundle_path: &str, has_window: bool) -> String {
    // Finder always runs, and macOS 27's only comes to the front when asked to open, without a window.
    // Given the home folder it always opens one. It is started first when it isn't there.
    if app == "com.apple.finder" && !has_window {
        return format!("pgrep -x Finder >/dev/null || {{ launchctl kickstart gui/$(id -u)/com.apple.Finder >/dev/null 2>&1; sleep 2; }}; \
            {OPEN}\"$HOME\" || {OPEN}-a /System/Library/CoreServices/Finder.app");
    }
    let mut command = open_command(app);
    // Its path when macOS doesn't know its id yet: macOS 27 lists a newly copied app late.
    if bundle_path.starts_with('/') && bundle_path != app {
        let path = shell_quote(bundle_path);
        command += &format!(" 2>/dev/null || {{ test -d {path} && {OPEN}{path}; }}");
    }
    if app == "com.apple.dt.Xcode" {
        // Its first launch, also after each update, installs components and asks for an administrator's
        // password. This account's sudo needs none, so that is done here first (~30 s, once).
        command = format!("xcodebuild -checkFirstLaunchStatus >/dev/null 2>&1 || {{ sudo -n xcodebuild -license accept; sudo -n xcodebuild -runFirstLaunch; }} >/dev/null 2>&1; {command}");
    }
    command
}

/// C:\Users\x\file.txt -> "$HOME"/'Windows/C/Users/x/file.txt', as the shared drives show it, quoted for
/// macOS's shell. None for paths they don't cover (\\server\share, \\?\...).
fn on_share(path: &Path) -> Option<String> {
    let path = path.to_str()?.replace('\\', "/");
    let (drive, rest) = path.split_once(":/")?;
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() { return None; }
    Some(in_home(format!("Windows/{}/{rest}", drive.to_ascii_uppercase()).trim_end_matches('/')))
}

fn in_home(path: &str) -> String { format!("\"$HOME\"/{}", shell_quote(path)) }

/// "<name> <value>" as the arguments of rwsm-appearance.sh, when both are ones it knows. They end up in a shell in macOS.
pub fn appearance_change(change: &str) -> Option<String> {
    let (name, value) = change.split_once(' ')?;
    let one_of = |all: &[&str]| all.contains(&value);
    let fits = match name {
        "theme" => one_of(&["auto", "light", "dark"]),
        "accent" => one_of(&["multicolor", "-1", "0", "1", "2", "3", "4", "5", "6"]),
        "glass" => one_of(&["clear", "tinted"]),
        "transparency" => one_of(&["0", "1"]),   // 1: reduced
        "icons" => one_of(&["default", "dark", "clear", "tinted"]),
        "sidebar" => one_of(&["1", "2", "3"]),
        "scrollbars" => one_of(&["Automatic", "WhenScrolling", "Always"]),
        "wallpaper" => value.starts_with("/System/Library/Desktop Pictures/") && !value.contains("/../"),
        _ => false,
    };
    fits.then(|| format!(" {name} {}", shell_quote(value)))
}

fn appearance_of(lines: &str) -> Value {
    let mut all = json!({ "ok": true, "ready": true });
    let mut pictures = vec![];
    for (name, value) in lines.lines().filter_map(|l| l.split_once('=')) {
        if name == "picture" { pictures.push(value); } else { all[name] = value.into(); }
    }
    all["pictures"] = pictures.into();
    all
}

// Settings > macOS > Appearance while macOS isn't running: what it had last, and the changes that wait for it.
const LAST_LOOK: &str = "appearance.json";
const KEPT_LOOK: &str = "appearance-pending.json";
/// Stays among what waits: macOS forgets it at each startup.
const STANDING: &str = "transparency";
/// The window's changes and the upkeep's both touch what waits.
static LOOK: Mutex<()> = Mutex::new(());

fn kept(root: &Path) -> serde_json::Map<String, Value> { paths::saved(root, KEPT_LOOK).as_object().cloned().unwrap_or_default() }

fn save_kept(root: &Path, waiting: serde_json::Map<String, Value>) -> bool {
    let file = paths::config(root, KEPT_LOOK);
    if waiting.is_empty() { fs::remove_file(file).is_ok() } else { fs::write(file, Value::from(waiting).to_string()).is_ok() }
}

fn forget(root: &Path, name: &str) {
    let mut waiting = kept(root);
    if waiting.remove(name).is_some() { save_kept(root, waiting); }
}

/// What macOS had chosen when RWSM last saw it, as the changes that wait will leave it.
pub fn appearance_kept(root: &Path) -> Value {
    let mut all = paths::saved(root, LAST_LOOK);
    if !all.is_object() { all = json!({}); }
    for (name, value) in kept(root) { all[name] = value; }
    (all["ok"], all["ready"]) = (true.into(), false.into());
    all
}

/// Keeps a change for when macOS runs. `name` is one that `appearance_change` knows; "wallpaper" may also be a picture of this PC.
pub fn keep_appearance(root: &Path, name: &str, value: &str) -> bool {
    let _one = lock(&LOOK);
    let mut waiting = kept(root);
    waiting.insert(name.into(), value.into());
    save_kept(root, waiting)
}

#[cfg(test)]
mod appearance_tests {
    use super::*;

    #[test]
    fn changes_wait_for_macos() {
        let root = std::env::temp_dir().join(format!("rwsm-look-{}", std::process::id()));
        fs::create_dir_all(paths::config(&root, "")).unwrap();
        // Nothing seen yet.
        assert_eq!(appearance_kept(&root), json!({ "ok": true, "ready": false }));
        fs::write(paths::config(&root, LAST_LOOK), json!({ "ready": true, "theme": "light", "accent": "4" }).to_string()).unwrap();
        assert!(keep_appearance(&root, "theme", "auto") && keep_appearance(&root, "theme", "dark"));
        let all = appearance_kept(&root);
        assert_eq!((all["ready"].as_bool(), all["theme"].as_str(), all["accent"].as_str()), (Some(false), Some("dark"), Some("4")));
        forget(&root, "theme");
        assert_eq!(appearance_kept(&root)["theme"], "light");
        assert!(!paths::config(&root, KEPT_LOOK).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_known_changes_reach_macos() {
        assert_eq!(appearance_change("theme dark").unwrap(), " theme 'dark'");
        assert_eq!(appearance_change("transparency 1").unwrap(), " transparency '1'");
        assert_eq!(appearance_change("wallpaper /System/Library/Desktop Pictures/A B.heic").unwrap(), " wallpaper '/System/Library/Desktop Pictures/A B.heic'");
        for bad in ["theme", "theme dark; rm -rf ~", "accent 7", "wallpaper /etc/passwd", "wallpaper /System/Library/Desktop Pictures/../../x", "other 1"] {
            assert_eq!(appearance_change(bad), None, "{bad}");
        }
        let all = appearance_of("theme=dark\npicture=/a.heic\nnoise\npicture=/b.heic");
        assert_eq!((all["theme"].as_str(), all["pictures"].as_array().unwrap().len()), (Some("dark"), 2));
    }
}

impl Streamer {
    /// Runs a short command in macOS over the open shell: its exit code and what it wrote.
    pub fn quick(&self, command: &str, seconds: u64) -> Option<(i32, String)> {
        crate::ssh::touch();
        let done = self.quietly(command, seconds);
        crate::ssh::touch();
        done
    }

    /// The same without counting as use of macOS, which would keep it from being paused.
    pub fn quietly(&self, command: &str, seconds: u64) -> Option<(i32, String)> {
        let mut shell = lock(&self.shell);
        for _ in 0..2 {
            if shell.as_mut().is_none_or(|s| !matches!(s.ssh.try_wait(), Ok(None))) { *shell = Shell::open(&self.root); }
            match shell.as_mut()?.run(command, Duration::from_secs(seconds)) {
                Ok(done) => return Some(done),
                Err(e) => {
                    *shell = None;
                    if e == RecvTimeoutError::Timeout { return None; }
                }
            }
        }
        None
    }

    fn exec(&self, command: &str, seconds: u64) -> Option<(i32, String)> { crate::ssh::exec(&self.root, command, Duration::from_secs(seconds)) }

    /// Copies one of RWSM's scripts into macOS and runs it.
    fn script(&self, name: &str, arguments: &str, seconds: u64) -> Option<(i32, String)> {
        let there = format!("Library/Caches/RWSM/{name}");
        if !crate::ssh::copy_in(&self.root, &self.root.join("src\\rwsm-guest\\agent").join(name), &there) { return None; }
        self.exec(&format!("zsh ~/{there}{arguments}"), seconds)
    }

    /// What macOS has chosen in its appearance settings, after `change` (from `appearance_change`) if any.
    pub fn appearance(&self, change: &str) -> Option<Value> {
        let (code, out) = self.script("rwsm-appearance.sh", change, 30)?;
        if code != 0 { return None; }
        let all = appearance_of(&out);
        let _ = fs::write(paths::config(&self.root, LAST_LOOK), all.to_string());
        Some(all)
    }

    fn make(&self, name: &str, value: &str) -> Option<Value> {
        // A macOS path starts with "/", a picture of this PC doesn't.
        if name == "wallpaper" && !value.starts_with('/') { return self.set_wallpaper(Path::new(value)); }
        self.appearance(&appearance_change(&format!("{name} {value}"))?)
    }

    /// Makes a change now, which also ends one of the same name that still waits.
    pub fn change_appearance(&self, name: &str, value: &str) -> Option<Value> {
        if name == STANDING && !keep_appearance(&self.root, name, value) { return None; }
        let _one = lock(&LOOK);
        if name != STANDING { forget(&self.root, name); }
        self.make(name, value)
    }

    /// Each time macOS comes up: makes the changes that wait and notes what it has chosen. One that doesn't work waits for the next time.
    pub fn sync_appearance(&self) {
        let _one = lock(&LOOK);
        let waiting = kept(&self.root);
        if waiting.is_empty() { self.appearance(""); }
        for (name, value) in waiting {
            let value = value.as_str().unwrap_or_default();
            // A picture that is gone from this PC can't be brought any more.
            let gone = name == "wallpaper" && !value.starts_with('/') && !Path::new(value).exists();
            if gone || self.make(&name, value).is_some() { if name != STANDING { forget(&self.root, &name); } }
            else { log::event(&self.root, log::Level::Warn, "appearance", &format!("macOS didn't take the change of {name}; tried again when it next starts")); }
        }
    }

    /// Copies a picture from this PC into macOS and makes it the wallpaper.
    pub fn set_wallpaper(&self, file: &Path) -> Option<Value> {
        // A name of its own for each picture: macOS keeps showing what it read under one name.
        let name: String = file.file_name()?.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
        let to = format!("Pictures/RWSM-{name}");
        if !crate::ssh::copy_in(&self.root, file, &to) { return None; }
        self.appearance(&format!(" wallpaper {}", in_home(&to)))
    }

    /// Opens an app by its id, path or name; `bundle_path` is where it is in macOS, when known.
    pub fn launch_app(&self, app: &str, bundle_path: &str) -> Result<(), String> {
        self.desktop_hidden.store(false, Relaxed);
        let has_window = {
            let st = &mut *self.state();
            let shown = st.wins.values().any(|w| is_app_of(app, w));
            if !shown { st.launching.insert(app.into()); }
            st.wins.values().any(|w| w.bundle == app)
        };
        let result = self.quick(&launch_command(app, bundle_path, has_window), if app == "com.apple.dt.Xcode" { 300 } else { 30 });
        if let Some((0, _)) = result {
            self.last_input.store(win::ticks(), Relaxed);
            if !app.contains('/') && app.contains('.') { self.remember_recent(app); }
            // macOS brings the app forward, but doesn't know that its window is minimized or covered on Windows.
            let front = self.state().real().filter(|w| w.is_app() && is_app_of(app, w)).max_by_key(|w| (!w.minimized, w.z)).map(|w| w.wid);
            if let Some(wid) = front { self.compositor.activate(BASE | wid as u64); }
            return Ok(());
        }
        self.state().launching.remove(app);
        Err(match result {
            Some((_, out)) if !out.trim().is_empty() => out,
            Some((code, _)) => format!("exit {code}"),
            None => "macOS didn't answer".into(),
        })
    }

    /// Why an app that was opened shows no window, as rwsm-app-check.sh says: "<reason> <detail>".
    pub fn check_app(&self, bundle_path: &str) -> Option<String> {
        if bundle_path.is_empty() { return None; }
        let (_, out) = self.script("rwsm-app-check.sh", &format!(" {}", shell_quote(bundle_path)), 30)?;
        out.lines().find_map(|l| l.split_once("CHECK ")).map(|(_, why)| why.trim().to_string())
    }

    fn recent_file(&self) -> PathBuf { paths::config(&self.root, "recent-apps.txt") }

    fn remember_recent(&self, app: &str) {
        let _one = lock(&self.recent);
        let before = fs::read_to_string(self.recent_file()).unwrap_or_default();
        let ids: Vec<&str> = std::iter::once(app).chain(before.lines().filter(|l| !l.is_empty() && *l != app)).take(6).collect();
        let _ = fs::write(self.recent_file(), ids.join("\n") + "\n");
    }

    /// Reads the programs of the apps used last into macOS's memory. Only the programs: whole apps
    /// have thousands of files, which kept a slow disk so busy that apps didn't open.
    fn prewarm(&self) {
        let recent = fs::read_to_string(self.recent_file()).unwrap_or_default();
        let ids: Vec<String> = recent.lines().filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))).take(3).map(String::from).collect();
        if ids.is_empty() { return; }
        self.background(move |s| {
            if !s.wait(15) || !s.watching() { return; }
            s.quick(&format!("( ( for id in {}; do \
                p=$(osascript -l JavaScript -e \"ObjC.import('AppKit'); $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier('$id').path.js\" 2>/dev/null); \
                [[ -n $p && -d \"$p/Contents/MacOS\" ]] && taskpolicy -b find \"$p/Contents/MacOS\" -maxdepth 1 -type f -size -96M -exec cat {{}} + >/dev/null 2>&1; \
                done ) </dev/null &>/dev/null & )", ids.join(" ")), 15);
        });
    }

    /// Desktop mode shows macOS as a Mac does, with the Dock and the icons on the desktop. Otherwise the
    /// Dock is hidden for good, out of the windows cut from the screen. The file tells rwsm-trim.sh.
    pub(super) fn apply_desktop_profile(&self, on: bool) {
        let (file, hide, delay, icons) = if on {
            ("sudo -n mkdir -p /Library/RWSM; sudo -n touch", false, "defaults delete com.apple.dock autohide-delay 2>/dev/null; defaults delete com.apple.dock autohide-time-modifier 2>/dev/null", true)
        } else {
            ("sudo -n rm -f", true, "defaults write com.apple.dock autohide-delay -float 86400; defaults write com.apple.dock autohide-time-modifier -float 0", false)
        };
        self.quietly(&format!("{file} /Library/RWSM/desktop-mode; d=0; f=0; \
            if [ \"$(defaults read com.apple.dock autohide 2>/dev/null)\" != {} ]; then defaults write com.apple.dock autohide -bool {hide}; {delay}; d=1; fi; \
            if [ \"$(defaults read com.apple.finder CreateDesktop 2>/dev/null)\" != {} ]; then defaults write com.apple.finder CreateDesktop -bool {icons}; f=1; fi; \
            [ $d = 1 ] && killall Dock 2>/dev/null; [ $f = 1 ] && killall Finder 2>/dev/null; true", hide as u8, icons as u8), 15);
    }

    /// Puts Windows' copied text on macOS's clipboard.
    pub fn set_clipboard(&self, text: String) {
        if text.is_empty() || text.len() > 1_000_000 || !self.watching() { return; }
        if std::mem::replace(&mut *lock(&self.clipboard), text.clone()) == text { return; }   // it came from macOS
        self.background(move |s| { s.quick(&format!("printf %s '{}' | base64 -D | LANG=en_US.UTF-8 pbcopy", crate::guest::base64(text.as_bytes())), 15); });
    }

    // The Windows drives in macOS, in ~/Windows.

    /// Where RWSM serves them, and whether macOS shows them: at once, and each time macOS comes up.
    pub fn set_share(&self, url: &str, on: bool) {
        *lock(&self.share) = Share { url: url.into(), on };
        if self.watching() { self.background(|s| s.mount_share()); }
    }

    fn mount_share(&self) {
        let (url, on) = { let share = lock(&self.share); (share.url.clone(), share.on) };
        if url.is_empty() { return; }
        const MOUNTED: &str = "mount | grep -q \" on $HOME/Windows \"";
        if !on { self.quick(&format!("{MOUNTED} && umount ~/Windows; true"), 30); return; }
        // macOS's own WebDAV client; -S: never a dialog.
        self.quick(&format!("mkdir -p ~/Windows; {MOUNTED} || /sbin/mount_webdav -S -v Windows {} ~/Windows", shell_quote(&url)), 30);
        // Windows' Desktop, Documents and Downloads beside the Mac's: links in the home folder and Finder's
        // sidebar, and once, "Save" starts in Windows' Documents.
        let mut command = format!("{MOUNTED} || exit 0; ");
        for (name, folder) in [("Windows Desktop", &FOLDERID_Desktop), ("Windows Documents", &FOLDERID_Documents), ("Windows Downloads", &FOLDERID_Downloads)] {
            if let Some(to) = shell::known_folder(folder).and_then(|f| on_share(&f)) { command += &format!("[ -d {to} ] && ln -sfn {to} {}; ", in_home(name)); }
        }
        command = format!("( {command}\
            if [ ! -e ~/Library/Caches/RWSM/.finder-sidebar ]; then \
            for f in \"$HOME/Windows\" \"$HOME/Windows Desktop\" \"$HOME/Windows Documents\" \"$HOME/Windows Downloads\"; do \
            [ -e \"$f\" ] && /usr/bin/sfltool add-item com.apple.LSSharedFileList.FavoriteItems \"file://$f/\" >/dev/null 2>&1; done; \
            [ -d \"$HOME/Windows Documents\" ] && defaults write -g NSNavLastRootDirectory -string \"$HOME/Windows Documents\"; \
            mkdir -p ~/Library/Caches/RWSM && touch ~/Library/Caches/RWSM/.finder-sidebar; fi; true )");
        self.quick(&command, 30);
    }

    /// Opens Finder at the Windows drives.
    pub fn show_windows_drives(&self) {
        self.mount_share();
        self.quick("mkdir -p ~/Windows; open ~/Windows", 15);
    }

    /// Opens files dropped on a Mac app's window in that app: in place when they are on a shared drive, so
    /// that saving writes the Windows file, else as a copy in ~/Downloads.
    pub(super) fn open_files(&self, app: String, files: Vec<PathBuf>) {
        self.background(move |s| {
            let share = { let share = lock(&s.share); share.on && !share.url.is_empty() };
            if share { s.mount_share(); }
            let mut arguments = String::new();
            for file in files {
                let there = on_share(&file).filter(|_| share).or_else(|| {
                    let name = file.file_name().filter(|_| !file.is_dir())?.to_string_lossy();
                    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
                    s.quick("mkdir -p ~/Downloads/RWSM", 10);
                    let to = format!("Downloads/RWSM/{name}");
                    crate::ssh::copy_in(&s.root, &file, &to).then(|| in_home(&to))
                });
                if let Some(there) = there { arguments += &format!(" {there}"); }
            }
            if arguments.is_empty() { return; }
            let with = match &app[..] {
                "com.apple.finder" => " -R".into(),   // shows them
                id if apps::safe_bundle_id(id) => format!(" -b {}", shell_quote(id)),
                _ => String::new(),
            };
            s.quick(&format!("open{with}{arguments}"), 20);
        });
    }

    // After macOS has come up.

    /// Once per connection, when the reporter has started.
    pub(super) fn after_connecting(&self) {
        // The first answer can come before Setup Assistant closes: no apps or cleaning up under it.
        while !self.desktop_ready() { if !self.wait(1) { return; } }
        // scp doesn't create folders, and macOS's own cleaning can remove these.
        self.quick("mkdir -p ~/Library/Caches/RWSM/icons ~/Library/Caches/RWSM/inbox", 15);
        if let Some(set_zone) = timezone::host().and_then(|zone| timezone::guest_command(&zone)) { self.exec(&set_zone, 20); }
        let Some((code, _)) = self.script("rwsm-trim.sh", "", 120) else { return };
        self.apply_desktop_profile(self.desktop_mode());
        self.prewarm();
        self.mount_share();
        // Later, so that the first app has the disk to itself.
        if code == 0 { self.background(|s| if s.wait(25) && s.watching() { s.clean_after_setup(); }); }
        self.background(|s| if s.wait(60) && s.watching() { s.fetch_system_icons(); });
    }

    /// macOS's own apps' icons (Finder, Calculator...), drawn once inside macOS for the "System Apps" folder,
    /// into runtime\apps\icons\system\<bundle id>.png.
    fn fetch_system_icons(&self) {
        let folder = self.root.join("runtime\\apps\\icons\\system");
        if folder.join("complete").exists() { return; }
        const PACK: &str = "Library/Caches/RWSM/system-icons.tar";
        let Some((0, out)) = self.script("rwsm-system-icons.sh", &format!(" ~/{PACK}"), 11 * 60) else { return };
        let mut counts = out.split("ICONS ").nth(1).unwrap_or("").split_whitespace().map_while(|n| n.parse::<u32>().ok());
        let (done, total) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
        if done == 0 || fs::create_dir_all(&folder).is_err() { return; }
        let pack = folder.join("system-icons.tar");
        if !crate::ssh::copy_out(&self.root, PACK, &pack) { return; }
        child::status(Command::new("C:\\Windows\\System32\\tar.exe").arg("-xf").arg(&pack).arg("-C").arg(&folder), Duration::from_secs(60));
        let _ = fs::remove_file(pack);
        // A few apps have no id. A slow first run that stopped early is tried again next time.
        if total > 0 && done + 3 >= total { let _ = fs::write(folder.join("complete"), format!("{done}\n")); }
    }

    /// Makes the iOS Simulator's devices lighter once its window is open. A device's first start takes
    /// minutes, so again every 30 s while the script says one is starting.
    pub(super) fn tune_simulators(&self) {
        let last = self.simulators_tuned.load(Relaxed);
        if last > 0 && since(last) < 20_000 { return; }
        self.simulators_tuned.store(win::ticks(), Relaxed);
        self.background(|s| for round in 0..30 {
            if !s.wait(if round > 0 { 30 } else { 5 }) { return; }
            if !s.script("rwsm-sim-tune.sh", "", 120).is_some_and(|(_, out)| out.contains("BOOTING")) { return; }
        });
    }

    /// Once after setup, when macOS runs, signs in and answers: removes the installer's leftovers inside
    /// macOS (17 GB) and its images on Windows.
    fn clean_after_setup(&self) {
        let file = |name| paths::config(&self.root, name);
        if !file("runtime-ready.json").exists() || file("setup-cleaned").exists() { return; }
        // Whatever stops this, the next start tries again.
        if !crate::ssh::copy_in(&self.root, &self.root.join("src\\rwsm-guest\\agent\\rwsm-shrink.sh"), "Library/Caches/RWSM/rwsm-shrink.sh") { return; }
        let Some((0, out)) = self.exec("taskpolicy -b zsh ~/Library/Caches/RWSM/rwsm-shrink.sh --leftovers-only", 15 * 60) else { return };
        let mut freed = 0;
        // A download in progress ends in .part and stays.
        for image in fs::read_dir(crate::vm::installers(&self.root)).into_iter().flatten().flatten() {
            let finished = image.path().extension().is_some_and(|e| ["img", "dmg", "pkg"].iter().any(|x| e.eq_ignore_ascii_case(x)));
            let Ok(info) = image.metadata() else { continue };
            if finished && info.is_file() && fs::remove_file(image.path()).is_ok() { freed += info.len(); }
        }
        let _ = fs::write(file("setup-cleaned"), format!("installer images removed: {} MB\n{out}", freed >> 20));
        // The disk image gives the space back only when it is rewritten, which the service does when macOS is idle.
        let _ = fs::write(file("compact-pending"), "after setup\n");
        log::append(&self.root, "window-stream.log", "Removed the installer's leftovers\n");
    }

    /// Brings an app to the front.
    pub(super) fn raise(&self, app: String) { self.background(move |s| { s.quick(&open_command(&app), 15); }); }
}

/// Whether this window belongs to the app, given as an id, a path or a name.
pub(super) fn is_app_of(app: &str, w: &Win) -> bool { app == w.bundle || app == w.owner || app.contains('/') && crate::guest::app_name(app) == w.owner }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_apps() {
        assert!(open_command("com.apple.Safari").contains("asuser") && open_command("com.apple.Safari").ends_with("open -b 'com.apple.Safari'"));
        assert!(open_command("/Applications/Alice's App.app").ends_with(r"open '/Applications/Alice'\''s App.app'"));
        assert!(open_command("Notes").ends_with("open -a 'Notes'"));
        // Finder without a window is given a folder; with one it only comes to the front.
        assert!(launch_command("com.apple.finder", "/System/Library/CoreServices/Finder.app", false).contains("open \"$HOME\""));
        assert_eq!(launch_command("com.apple.finder", "", true), open_command("com.apple.finder"));
        assert!(launch_command("a.b", "/Applications/Bob's.app", false).contains(r"test -d '/Applications/Bob'\''s.app'"));
        assert_eq!(launch_command("a.b", "", false), open_command("a.b"));
    }

    #[test]
    fn finds_files_on_the_shared_drives() {
        let there = |p: &str| on_share(Path::new(p));
        assert_eq!(there(r"c:\Users\a $b\it's.txt").unwrap(), r#""$HOME"/'Windows/C/Users/a $b/it'\''s.txt'"#);
        assert_eq!(there(r"D:\").unwrap(), r#""$HOME"/'Windows/D'"#);
        assert_eq!([there(r"\\server\share\a"), there(r"\\?\C:\a"), there("a.txt")], [None, None, None]);
    }

    #[test]
    fn reads_a_shell() {
        // cmd.exe stands in for macOS's shell: what matters is finding the end of the output. Not through
        // `child`: its own test closes the job all tests share, and then nothing starts any more.
        let mut ssh = Command::new("cmd").args(["/d", "/q", "/k", "prompt $s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut shell = Shell { input: ssh.stdin.take().unwrap(), output: lines(ssh.stdout.take().unwrap()), ssh };
        let done = shell.run("echo one& echo two& echo __RWSM_RC__ 7& rem ", Duration::from_secs(10)).unwrap();
        assert!(done.0 == 7 && done.1.contains("one") && done.1.contains("two"), "{done:?}");
        assert_eq!(shell.run("set /p wait=& rem ", Duration::from_millis(100)), Err(RecvTimeoutError::Timeout));
    }
}
