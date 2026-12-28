//! The Mac apps RWSM knows, and importing one from a .app, .dmg, .pkg or archive on Windows.
use crate::{child, paths};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// An app's id (CFBundleIdentifier, set by whoever made the app) names its icon file and is quoted in
/// its shortcut: with a path separator, "..", a quote or another character Windows refuses in a file
/// name it could write, delete or quote outside them. Spaces are fine ("local.rwsm.<name>").
pub fn safe_bundle_id(id: &str) -> bool {
    !["", ".", ".."].contains(&id) && id.len() <= 255 && !id.contains(|c: char| c < ' ' || "\\/:*?\"<>|".contains(c))
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Arch { #[default] Unknown, X86_64, Arm64, Universal }

impl Arch {
    const NAMES: [(Arch, &str); 4] = [(Arch::Unknown, "unknown"), (Arch::X86_64, "x86_64"), (Arch::Arm64, "arm64"), (Arch::Universal, "universal (x86_64+arm64)")];
    pub fn name(self) -> &'static str { Arch::NAMES.iter().find(|(a, _)| *a == self).unwrap().1 }
    pub fn from_name(name: &str) -> Arch { Arch::NAMES.iter().find(|(_, n)| *n == name).map_or(Arch::Unknown, |(a, _)| *a) }
}

#[derive(Clone, Debug, Default)]
pub struct App {
    pub id: String,
    pub name: String,
    pub version: String,
    pub min_macos: String,
    /// The .app, or the program itself.
    pub bundle_path: String,
    pub executable_path: String,
    /// The .icns, when it is on Windows. Not saved.
    pub icon_path: Option<PathBuf>,
    pub arch: Arch,
}

impl App {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "version": self.version, "min_macos": self.min_macos, "bundle_path": self.bundle_path,
            "executable_path": self.executable_path, "arch": self.arch.name(), "requires_arm64_translation": self.arch == Arch::Arm64,
        })
    }

    fn from_json(v: &Value) -> App {
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        App {
            id: text("id"), name: text("name"), version: text("version"), min_macos: text("min_macos"), bundle_path: text("bundle_path"),
            executable_path: text("executable_path"), icon_path: None, arch: Arch::from_name(&text("arch")),
        }
    }
}

/// Which processors a Mach-O program is for.
pub fn macho_arch(file: &Path) -> Arch {
    let mut head = Vec::new();
    if fs::File::open(file).and_then(|f| f.take(8 + 16 * 20).read_to_end(&mut head)).is_err() { return Arch::Unknown; }
    let word = |at: usize, big: bool| head.get(at..at + 4).map_or(0, |b| {
        let b = b.try_into().unwrap();
        if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    });
    const X86_64: u32 = 0x0100_0007;
    const ARM64: u32 = 0x0100_000c;
    let cpus: Vec<u32> = match (word(0, false), word(0, true)) {
        (0xfeed_facf, _) => vec![word(4, false)],
        (first, second) if first == 0xcafe_babe || second == 0xcafe_babe => {
            let big = second == 0xcafe_babe;
            let count = word(4, big) as usize;
            if count > 16 { return Arch::Unknown; }   // a Java class starts with the same bytes
            (0..count).map(|i| word(8 + i * 20, big)).collect()
        }
        _ => return Arch::Unknown,
    };
    match (cpus.contains(&X86_64), cpus.contains(&ARM64)) {
        (true, true) => Arch::Universal,
        (true, false) => Arch::X86_64,
        (false, true) => Arch::Arm64,
        _ => Arch::Unknown,
    }
}

/// The string after this key in an XML property list.
fn plist_string(xml: &str, key: &str) -> Option<String> {
    let after = xml.split_once(&format!("<key>{key}</key>"))?.1.split_once("<string>")?.1;
    Some(after.split_once("</string>")?.0.to_string()).filter(|s| !s.is_empty())
}

fn files_in(folder: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file())
}

/// What a .app folder or a Mach-O program is.
pub fn inspect(path: &Path) -> Result<App, String> {
    if !path.exists() { return Err(format!("Path does not exist: {}", path.display())); }
    let full = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let mut app = App { bundle_path: full.to_string_lossy().into_owned(), ..App::default() };
    if !path.is_dir() {
        app.name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        app.id = format!("local.macho.{}", app.name);
        app.executable_path = app.bundle_path.clone();
        app.arch = macho_arch(path);
        return if app.arch == Arch::Unknown { Err("File is not a recognized Mach-O executable or .app bundle.".into()) } else { Ok(app) };
    }
    let contents = path.join("Contents");
    let plist = fs::read(contents.join("Info.plist")).map_err(|_| "Not a valid .app bundle (missing Contents/Info.plist)")?;
    let xml = String::from_utf8_lossy(&plist);
    let value = |key| plist_string(&xml, key);
    app.name = value("CFBundleDisplayName").or_else(|| value("CFBundleName"))
        .unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    app.id = value("CFBundleIdentifier").unwrap_or_else(|| format!("local.rwsm.{}", app.name));
    app.version = value("CFBundleShortVersionString").unwrap_or_default();
    app.min_macos = value("LSMinimumSystemVersion").unwrap_or_default();
    // Apple's own apps have a binary Info.plist, which names nothing here: look at what is there.
    let program = value("CFBundleExecutable").map(|name| contents.join("MacOS").join(name));
    let program = program.filter(|p| macho_arch(p) != Arch::Unknown)
        .or_else(|| files_in(&contents.join("MacOS")).find(|p| macho_arch(p) != Arch::Unknown));
    if let Some(p) = program {
        app.arch = macho_arch(&p);
        app.executable_path = p.to_string_lossy().into_owned();
    }
    let resources = contents.join("Resources");
    app.icon_path = value("CFBundleIconFile")
        .map(|name| resources.join(if name.contains('.') { name } else { name + ".icns" }))
        .filter(|p| p.exists())
        .or_else(|| files_in(&resources).find(|p| p.extension().is_some_and(|e| e == "icns")));
    Ok(app)
}

const SEVEN_ZIP: &str = "C:\\Program Files\\7-Zip\\7z.exe";

/// Everything below this folder, not following links.
fn walk(folder: &Path, visit: &mut impl FnMut(&fs::DirEntry, fs::FileType)) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        visit(&entry, kind);
        if kind.is_dir() { walk(&entry.path(), visit); }
    }
}

/// The app nearest to the top of this folder, past the helpers inside other apps.
fn find_app(folder: &Path) -> Option<PathBuf> {
    let mut found = Vec::new();
    walk(folder, &mut |entry, kind| {
        let path = entry.path();
        let text = path.to_string_lossy();
        if kind.is_dir() && path.extension().is_some_and(|e| e == "app")
            && !["__MACOSX", "\\Contents\\Frameworks\\", "\\Contents\\Library\\"].iter().any(|part| text.contains(part))
            && path.join("Contents\\Info.plist").exists() && path.join("Contents\\MacOS").exists() {
            found.push(path);
        }
    });
    found.into_iter().min_by_key(|p| p.components().count())
}

/// Whether 7-Zip can open this file: by its name, or by how it starts when that says nothing.
fn is_container(file: &Path) -> bool {
    const KINDS: [&str; 16] = ["apfs", "hfs", "hfsx", "dmg", "pkg", "mpkg", "xar", "cpio", "zip", "tar", "gz", "tgz", "xz", "bz2", "img", "iso"];
    let extension = file.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    if KINDS.contains(&extension.as_str()) || file.file_name().is_some_and(|n| n == "Payload" || n == "Payload~") { return true; }
    let mut head = Vec::new();
    let _ = fs::File::open(file).and_then(|f| f.take(8).read_to_end(&mut head));
    [b"xar!".as_slice(), &[0x1f, 0x8b], b"PK\x03\x04", b"070701", b"070707"].iter().any(|start| head.starts_with(start))
}

fn unpack(archive: &Path, to: &Path) {
    let _ = fs::create_dir_all(to);
    // Its result says little: links macOS uses can't be made without Developer Mode, and that alone is an error.
    let mut out = std::ffi::OsString::from("-o");
    out.push(to);
    child::status(Command::new(SEVEN_ZIP).args(["x", "-y"]).arg(out).arg(archive), Duration::from_secs(120));
}

/// The app in a disk image, package or archive, unpacked to runtime\apps\extracted. They hold each
/// other: dmg > apfs > app, dmg > pkg > Payload > cpio > app, tar.gz > tar > app.
fn unpack_app(file: &Path) -> Result<PathBuf, String> {
    if !Path::new(SEVEN_ZIP).exists() { return Err(format!("7-Zip executable not found at {SEVEN_ZIP}")); }
    let folder = paths::root().join("runtime\\apps\\extracted").join(file.file_stem().unwrap_or_default());
    let _ = fs::remove_dir_all(&folder);
    unpack(file, &folder);
    if fs::read_dir(&folder).map_or(true, |mut d| d.next().is_none()) { return Err("Failed to extract archive with 7-Zip".into()); }
    if let Some(app) = find_app(&folder) { return Ok(app); }
    let mut opened: Vec<PathBuf> = Vec::new();
    for depth in 0..4 {
        let mut inside = Vec::new();
        walk(&folder, &mut |entry, kind| {
            let path = entry.path();
            if kind.is_file() && !opened.contains(&path) && is_container(&path) { inside.push(path); }
        });
        if inside.is_empty() { break; }
        for (i, container) in inside.into_iter().enumerate() {
            let stage = folder.join(format!("_stage_{depth}_{i}"));
            unpack(&container, &stage);
            opened.push(container);
            if let Some(app) = find_app(&stage) { return Ok(app); }
        }
    }
    Err("No valid macOS .app bundle found inside extracted package (staged original in W:\\Applications for native macOS installation).".into())
}

/// The list of apps, saved in runtime\config\apps.json.
pub struct Registry { file: PathBuf, apps: Vec<App> }

impl Default for Registry {
    fn default() -> Registry { Registry::load(paths::root().join("runtime\\config\\apps.json")) }
}

impl Registry {
    pub fn load(file: impl Into<PathBuf>) -> Registry {
        let file = file.into();
        // Older versions wrote paths in Windows' own code page and control characters as they are.
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap_or_default()).replace(|c: char| c < ' ' && !"\r\n\t".contains(c), " ");
        let apps = serde_json::from_str::<Vec<Value>>(&text).unwrap_or_default();
        Registry { file, apps: apps.iter().map(App::from_json).filter(|a| !a.id.is_empty()).collect() }
    }

    /// Whole or not at all: a half-written list would lose every app.
    pub fn save(&self) -> io::Result<()> {
        if let Some(folder) = self.file.parent() { fs::create_dir_all(folder)?; }
        let new = self.file.with_extension("json.tmp");
        fs::write(&new, format!("{:#}\n", self.to_json()))?;
        fs::rename(new, &self.file)
    }

    pub fn to_json(&self) -> Value { self.apps.iter().map(App::to_json).collect() }

    pub fn apps(&self) -> &[App] { &self.apps }

    pub fn find(&self, id: &str) -> Option<&App> { self.apps.iter().find(|a| a.id == id) }

    /// Adds an app, or replaces the one with its id. Doesn't save.
    pub fn upsert(&mut self, app: App) {
        if !safe_bundle_id(&app.id) { return; }
        match self.apps.iter_mut().find(|a| a.id == app.id) {
            Some(known) => *known = app,
            None => self.apps.push(app),
        }
    }

    /// Removes an app and saves. False when it isn't there.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.apps.len();
        self.apps.retain(|a| a.id != id);
        self.apps.len() != before && self.save().is_ok()
    }

    /// Adds an app from a path as Explorer copies it, unpacking it when needed, and saves.
    pub fn import(&mut self, path: &str) -> Result<App, String> {
        let path = Path::new(path.trim_matches([' ', '"', '\r', '\n']));
        if !path.exists() { return Err(format!("File or directory does not exist: {}", path.display())); }
        let mut found = path.to_path_buf();
        if path.is_file() {
            // Also where macOS sees it, to install it from there.
            let shared = paths::root().join("fs\\Applications");
            let _ = fs::create_dir_all(&shared);
            let _ = fs::copy(path, shared.join(path.file_name().unwrap_or_default()));
            if is_container(path) { found = unpack_app(path)?; }
        }
        let app = inspect(&found)?;
        if !safe_bundle_id(&app.id) { return Err("This app's bundle identifier has characters Windows can't use in a file name.".into()); }
        self.upsert(app.clone());
        self.save().map_err(|e| format!("The list of apps couldn't be saved: {e}"))?;
        Ok(app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("rwsm-apps-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn ids_stay_file_names() {
        for good in ["com.microsoft.Word", "local.rwsm.My App"] { assert!(safe_bundle_id(good)); }
        for bad in ["", "..", "..\\..\\..\\Users\\x\\evil", "../../x", "a\" --flag", "C:x"] { assert!(!safe_bundle_id(bad), "{bad}"); }
        let mut apps = Registry::load("none.json");
        apps.upsert(App { id: "..\\..\\evil".into(), name: "Evil".into(), ..App::default() });
        assert!(apps.apps().is_empty());
    }

    #[test]
    fn reads_processors() {
        let dir = folder("macho");
        let arch = |words: &[u32], big: bool| {
            let bytes: Vec<u8> = words.iter().flat_map(|w| if big { w.to_be_bytes() } else { w.to_le_bytes() }).collect();
            fs::write(dir.join("a"), bytes).unwrap();
            macho_arch(&dir.join("a"))
        };
        assert_eq!(arch(&[0xfeedfacf, 0x01000007], false), Arch::X86_64);
        assert_eq!(arch(&[0xfeedfacf, 0x0100000c], false), Arch::Arm64);
        assert_eq!(arch(&[0xcafebabe, 2, 0x01000007, 0, 0, 0, 0, 0x0100000c, 0, 0, 0, 0], true), Arch::Universal);
        assert_eq!(arch(&[0xcafebabe, 65], true), Arch::Unknown);   // a Java class
        assert_eq!(arch(&[1], false), Arch::Unknown);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imports_and_keeps_an_app() {
        let dir = folder("import");
        let app = dir.join("Test.app\\Contents");
        fs::create_dir_all(app.join("MacOS")).unwrap();
        fs::create_dir_all(app.join("Resources")).unwrap();
        fs::write(app.join("Info.plist"), "<key>CFBundleIdentifier</key>\n<string>org.example.Čaj</string><key>CFBundleName</key><string>A \"b\"</string><key>CFBundleExecutable</key><string>run</string>").unwrap();
        fs::write(app.join("MacOS\\run"), [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]).unwrap();
        fs::write(app.join("Resources\\x.icns"), "").unwrap();
        let file = dir.join("config\\apps.json");
        let added = Registry::load(&file).import(&format!("\"{}\"\r\n", dir.join("Test.app").display())).unwrap();
        assert_eq!((added.arch, added.icon_path), (Arch::Arm64, Some(app.join("Resources\\x.icns"))));
        let mut again = Registry::load(&file);
        let kept = again.find("org.example.Čaj").unwrap();
        assert_eq!((kept.name.as_str(), kept.arch), ("A \"b\"", Arch::Arm64));
        assert!(again.remove("org.example.Čaj") && !again.remove("org.example.Čaj"));
        assert!(Registry::load(&file).apps().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_the_list_older_versions_wrote() {
        let dir = folder("old");
        let file = dir.join("apps.json");
        fs::write(&file, b"[\n  {\n    \"id\": \"a.b\",\n    \"name\": \"Tab\x01le\",\n    \"bundle_path\": \"C:\\\\\xe8\",\n    \"arch\": \"universal (x86_64+arm64)\",\n    \"requires_arm64_translation\": false\n  }\n]\n").unwrap();
        let apps = Registry::load(&file);
        assert_eq!((apps.apps().len(), apps.apps()[0].arch), (1, Arch::Universal));
        fs::remove_dir_all(dir).unwrap();
    }
}
