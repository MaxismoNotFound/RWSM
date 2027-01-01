//! Mac apps in Windows' own places: the Start menu, the Desktop, file types and icons.
use crate::{paths, win};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows::core::{Interface, HSTRING, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_LOADFROMFILE, WM_SETICON};

/// Settings > "Group Mac apps in a Start menu folder" puts new shortcuts in this folder.
const START_MENU_FOLDER: &str = "RWSM Apps";

/// Makes a Windows icon from the best picture in an Apple .icns file.
pub fn icns_to_ico(icns: &Path, ico: &Path) -> io::Result<()> {
    let data = fs::read(icns)?;
    png_to_ico(best_png(&data).ok_or_else(|| io::Error::other("no PNG picture in this .icns file"))?, ico)
}

/// Makes a Windows icon of a 256x256 PNG picture.
pub fn png_to_ico(png: &[u8], ico: &Path) -> io::Result<()> {
    let mut file = vec![0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 1, 0, 32, 0];   // one icon, 256x256, 1 plane, 32 bits
    file.extend((png.len() as u32).to_le_bytes());
    file.extend(22u32.to_le_bytes());
    file.extend(png);
    if let Some(folder) = ico.parent() { fs::create_dir_all(folder)?; }
    // Under its own name only once whole: the window asks for icons while they are being made.
    let new = ico.with_extension("ico.tmp");
    fs::write(&new, file).and_then(|_| fs::rename(&new, ico)).inspect_err(|_| { let _ = fs::remove_file(&new); })
}

fn best_png(icns: &[u8]) -> Option<&[u8]> {
    // 256 pixels is what Windows wants, then 512, 128 and 1024.
    const BEST_FIRST: [&[u8]; 4] = [b"ic08", b"ic09", b"ic07", b"ic10"];
    let mut rest = icns.strip_prefix(b"icns")?.get(4..)?;
    let mut best: Option<(usize, &[u8])> = None;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[4..8].try_into().unwrap()) as usize;
        if size < 8 || size > rest.len() { break; }
        let (tag, picture) = (&rest[..4], &rest[8..size]);
        let rank = BEST_FIRST.iter().position(|t| *t == tag).unwrap_or(BEST_FIRST.len());
        if picture.starts_with(b"\x89PNG\r\n\x1a\n") && best.is_none_or(|(b, _)| rank < b) { best = Some((rank, picture)); }
        rest = &rest[size..];
    }
    best.map(|(_, picture)| picture)
}

/// Where an app's icon is kept, and next to it as "<id>.png" the picture macOS gave.
pub fn icon_file(id: &str) -> PathBuf { paths::root().join("runtime\\apps\\icons").join(format!("{id}.ico")) }

/// The icon macOS itself drew for an app that ships with it.
pub fn system_icon(id: &str) -> PathBuf { paths::root().join("runtime\\apps\\icons\\system").join(format!("{id}.png")) }

/// The pictures below this are empty placeholders, like Books' own.
pub const PLACEHOLDER: usize = 4096;

/// A whole PNG picture: a copy cut short has no end mark, and showed as an empty tile.
pub fn whole_png(png: &[u8]) -> bool {
    png.len() > 64 && png.starts_with(b"\x89PNG") && png[png.len() - 64..].windows(4).any(|w| w == b"IEND")
}

/// An app's icon as a PNG picture. Mends the .ico, which the Start menu and the taskbar show, when it is
/// missing or a placeholder and there is a better one.
pub fn icon_png(id: &str) -> Option<Vec<u8>> {
    let ico = icon_file(id);
    let shown = fs::read(&ico).ok().and_then(|f| f.get(22..).map(<[u8]>::to_vec)).filter(|png| png.starts_with(b"\x89PNG") && png.len() > 64);
    if shown.as_ref().is_some_and(|png| png.len() >= PLACEHOLDER) { return shown; }
    let system = fs::read(system_icon(id)).ok().filter(|png| png.len() >= PLACEHOLDER && whole_png(png));
    // Apps that ship with macOS have icons before they are added; those get no .ico yet.
    if let (Some(png), true) = (&system, ico.exists()) { let _ = png_to_ico(png, &ico); }
    system.or(shown).or_else(|| fs::read(ico.with_extension("png")).ok().filter(|png| whole_png(png)))
}

fn launcher() -> PathBuf { win::exe_dir().join("rwsmlaunch.exe") }

/// Text COM allocated, which is freed here.
fn take(text: PWSTR) -> String {
    let s = unsafe { text.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(text.0.cast())); }
    s
}

pub fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok().map(|p| take(p).into())
}

/// The Start menu's folder and the Desktop.
fn shortcut_folders() -> Option<(PathBuf, PathBuf)> { Some((known_folder(&FOLDERID_Programs)?, known_folder(&FOLDERID_Desktop)?)) }

fn new_link() -> windows::core::Result<IShellLinkW> { unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) } }

fn write_link(link: &Path, name: &str, id: &str, icon: &Path) -> windows::core::Result<()> {
    unsafe {
        let shell = new_link()?;
        let exe = launcher();
        shell.SetPath(&HSTRING::from(exe.as_path()))?;
        shell.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(&exe)))?;
        shell.SetArguments(&HSTRING::from(format!("\"{id}\"")))?;
        let _ = shell.SetDescription(&HSTRING::from(name));
        if icon.exists() { let _ = shell.SetIconLocation(&HSTRING::from(icon), 0); }
        // Its own name on the taskbar, so that it groups and pins as itself and not as RWSM.
        let _ = set_app_id(&shell.cast()?, &format!("RWSM.App.{id}"));
        shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link), true)
    }
}

pub fn set_app_id(store: &IPropertyStore, id: &str) -> windows::core::Result<()> {
    set_text(store, &PKEY_AppUserModel_ID, id)?;
    unsafe { store.Commit() }
}

fn set_text(store: &IPropertyStore, key: &PROPERTYKEY, text: &str) -> windows::core::Result<()> {
    unsafe {
        // PROPVARIANT frees it when dropped.
        let text = SHStrDupW(&HSTRING::from(text))?;
        let mut value = PROPVARIANT::default();
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = text;
        store.SetValue(key, &value)
    }
}

/// Gives a Mac app's window the app's own place in the taskbar, as its shortcuts have, and its icon.
/// Pinned there, it opens the app again.
pub fn identify_window(window: HWND, id: &str, name: &str) {
    let icon = Some(icon_file(id)).filter(|f| f.exists());
    let launcher = launcher();
    let handle = window as usize;   // a pointer can't go to another thread
    let set = || {
        let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(windows::Win32::Foundation::HWND(handle as _))? };
        // These go first, all three together, then the ID they belong to. Without them the window pins
        // rwsmd.exe itself to the taskbar; without the app's icon the launcher's stands in.
        if !name.is_empty() {
            set_text(&store, &PKEY_AppUserModel_RelaunchCommand, &format!("\"{}\" \"{id}\"", launcher.display()))?;
            set_text(&store, &PKEY_AppUserModel_RelaunchDisplayNameResource, name)?;
            set_text(&store, &PKEY_AppUserModel_RelaunchIconResource, &format!("{},0", icon.as_ref().unwrap_or(&launcher).display()))?;
        }
        set_text(&store, &PKEY_AppUserModel_ID, &format!("RWSM.App.{id}"))
    };
    on_sta(|| { let _ = set(); });
    let Some(icon) = &icon else { return };
    for (kind, size) in [(ICON_BIG, 32), (ICON_SMALL, 16)] {
        unsafe {
            let picture = LoadImageW(null_mut(), win::wide(icon).as_ptr(), IMAGE_ICON, size, size, LR_LOADFROMFILE);
            if !picture.is_null() { SendMessageW(window, WM_SETICON, kind as usize, picture as isize); }
        }
    }
}

/// Whether this shortcut is RWSM's for this app: another program's is never changed or removed.
fn is_our_link(link: &Path, id: &str) -> bool {
    let read = || unsafe {
        let shell = new_link()?;
        shell.cast::<IPersistFile>()?.Load(&HSTRING::from(link), STGM_READ)?;
        let (mut target, mut args) = (vec![0; 32768], [0; 4096]);
        shell.GetPath(&mut target, null_mut(), SLGP_RAWPATH.0 as u32)?;
        shell.GetArguments(&mut args)?;
        windows::core::Result::Ok((win::from_wide(&target), win::from_wide(&args)))
    };
    read().is_ok_and(|(target, args)| target.to_lowercase() == launcher().to_string_lossy().to_lowercase() && args == format!("\"{id}\""))
}

/// The names a shortcut may take, in order: "App", "App (macOS)", "App (macOS 2)"...
fn shortcut_names(app: &str) -> impl Iterator<Item = String> {
    let mut name = app.replace(|c: char| c < ' ' || "<>:\"/\\|?*".contains(c), " ");
    name.truncate(name.trim_end_matches([' ', '.']).len());
    if name.is_empty() { name = "Mac app".into(); }
    (0..100).map(move |n| match n {
        0 => format!("{name}.lnk"),
        1 => format!("{name} (macOS).lnk"),
        n => format!("{name} (macOS {n}).lnk"),
    })
}

/// Settings > General > Desktop shortcuts: "always", "never" or "ask" (the default).
pub fn desktop_choice() -> &'static str {
    match fs::read_to_string(paths::config(paths::root(), "desktop-shortcuts")).unwrap_or_default().trim() {
        "always" => "always",
        "never" => "never",
        _ => "ask",
    }
}

/// Whether this app has its shortcut on the Desktop.
pub fn on_desktop(name: &str, id: &str) -> bool {
    let Some((_, desktop)) = shortcut_folders() else { return false };
    on_sta(|| shortcut_names(name).map(|file| desktop.join(file)).any(|link| link.exists() && is_our_link(&link, id)))
}

/// Shell objects need a thread of their own kind, which the service's threads aren't.
pub fn on_sta<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| s.spawn(|| unsafe {
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = f();
        if started { CoUninitialize(); }
        result
    }).join().unwrap())
}

fn create_in(name: &str, id: &str, icon: &Path, start_menu: &Path, desktop: &Path, on_desktop: bool) -> Option<PathBuf> {
    on_sta(|| {
        let file = shortcut_names(name).find(|file| [start_menu, desktop].iter().all(|folder| {
            let link = folder.join(file);
            link.try_exists().is_ok_and(|there| !there || is_our_link(&link, id))
        }))?;
        let links = [start_menu.join(&file), desktop.join(&file)];
        // One that is there already is kept up to date.
        let wanted = if on_desktop || links[1].exists() { 2 } else { 1 };
        let made = links[..wanted].iter().map(|link| write_link(link, name, id, icon).is_ok()).fold(true, |all, ok| all & ok);
        made.then(|| links[0].clone())
    })
}

fn tell_explorer() { unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None); } }

/// Puts an app in the Start menu like a Windows app, with its icon, and on the Desktop too when asked to.
/// The shortcuts run rwsmlaunch.exe, which starts macOS when needed. Gives back the one in the Start
/// menu, or None when one of them couldn't be made.
pub fn create_shortcuts(name: &str, id: &str, on_desktop: bool) -> Option<PathBuf> {
    let (mut start_menu, desktop) = shortcut_folders()?;
    if paths::root().join("runtime\\config\\start-menu-folder").exists() {
        start_menu.push(START_MENU_FOLDER);
        let _ = fs::create_dir_all(&start_menu);
    }
    let link = create_in(name, id, &icon_file(id), &start_menu, &desktop, on_desktop);
    tell_explorer();
    link
}

pub fn remove_shortcuts(name: &str, id: &str) {
    let Some((programs, desktop)) = shortcut_folders() else { return };
    let grouped = programs.join(START_MENU_FOLDER);
    on_sta(|| for file in shortcut_names(name) {
        for link in [&programs, &desktop, &grouped].map(|folder| folder.join(&file)) {
            if link.exists() && is_our_link(&link, id) { let _ = fs::remove_file(link); }
        }
    });
    let _ = fs::remove_dir(grouped);   // only when its last app went
    tell_explorer();
}


/// Opens .dmg, .pkg and .app files with rwsmlaunch.exe, for this user.
pub fn register_file_types() -> Result<(), String> {
    let program = launcher();
    let program = program.display();
    for (extension, kind, description) in [
        (".dmg", "RWSM.MacDiskImage", "macOS Disk Image (RWSM)"),
        (".pkg", "RWSM.MacPackage", "macOS Installer Package (RWSM)"),
        (".app", "RWSM.MacAppBundle", "macOS Application Bundle (RWSM)"),
    ] {
        let set = |key: &str, value: &str| win::set_user_reg_string(&format!("Software\\Classes\\{key}"), "", value);
        if !(set(extension, kind) && set(kind, description)
            && set(&format!("{kind}\\shell\\open\\command"), &format!("\"{program}\" --install \"%1\""))
            && set(&format!("{kind}\\DefaultIcon"), &format!("\"{program}\",0"))) {
            return Err(format!("Failed to write HKCU shell association for {extension}"));
        }
    }
    tell_explorer();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("rwsm-shell-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn makes_an_icon() {
        let dir = folder("icon");
        let chunk = |tag: &[u8], last: u8| [tag, &17u32.to_be_bytes(), b"\x89PNG\r\n\x1a\n", &[last]].concat();
        fs::write(dir.join("a.icns"), [b"icns\0\0\0\x3b".to_vec(), chunk(b"ic10", 1), chunk(b"ic08", 2), chunk(b"ic09", 3)].concat()).unwrap();
        icns_to_ico(&dir.join("a.icns"), &dir.join("icons\\a.ico")).unwrap();
        let ico = fs::read(dir.join("icons\\a.ico")).unwrap();
        assert_eq!((ico.len(), ico[14], ico[18], ico[30]), (22 + 9, 9, 22, 2));
        assert!(!dir.join("icons\\a.ico.tmp").exists());
        fs::write(dir.join("b.icns"), "icns").unwrap();
        assert!(icns_to_ico(&dir.join("b.icns"), &dir.join("b.ico")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shortcuts_never_replace_others() {
        let dir = folder("links");
        let (start, desktop) = (dir.join("start"), dir.join("desktop"));
        for folder in [&start, &desktop] { fs::create_dir_all(folder).unwrap(); }
        fs::write(desktop.join("Foo Bar.lnk"), "someone else's").unwrap();
        let create = |id| create_in("Foo:Bar. ", id, Path::new(""), &start, &desktop, true);
        assert_eq!(create("a.b"), Some(start.join("Foo Bar (macOS).lnk")));
        assert_eq!(create("a.b"), Some(start.join("Foo Bar (macOS).lnk")));   // its own is written again
        assert_eq!(create("c.d"), Some(start.join("Foo Bar (macOS 2).lnk")));
        assert_eq!(fs::read(desktop.join("Foo Bar.lnk")).unwrap(), b"someone else's");
        assert!(!start.join("Foo Bar.lnk").exists() && desktop.join("Foo Bar (macOS).lnk").exists());
        let id = on_sta(|| unsafe {
            let link = new_link().unwrap();
            link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(start.join("Foo Bar (macOS).lnk").as_path()), STGM_READ).unwrap();
            link.cast::<IPropertyStore>().unwrap().GetValue(&PKEY_AppUserModel_ID).unwrap().to_string()
        });
        assert_eq!(id, "RWSM.App.a.b");
        // Without the Desktop asked for: none is made there, and one there already stays.
        assert_eq!(create_in("Baz", "e.f", Path::new(""), &start, &desktop, false), Some(start.join("Baz.lnk")));
        assert!(!desktop.join("Baz.lnk").exists());
        assert!(create_in("Foo:Bar. ", "a.b", Path::new(""), &start, &desktop, false).is_some() && desktop.join("Foo Bar (macOS).lnk").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
