//! The API on 127.0.0.1:17421, for RWSM's own programs only. A body is plain text ("on", an app's id, a
//! path); answers are JSON, with "ok" and "error" where something was asked for.
use crate::{desktop, service, Service};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Mutex;
use std::thread::{self, sleep};
use std::time::Duration;
use windows_sys::w;
use windows_sys::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use rwsm_runtime::apps::{safe_bundle_id, App};
use rwsm_runtime::log::{self, Level};
use rwsm_runtime::runtime::{screen_size, State};
use rwsm_runtime::{diagnostics, graphics, guest, host, paths, reims, runtime, shell, storage, win, VERSION};

const MOST: usize = 256 << 10;
const SECOND: Duration = Duration::from_secs(1);

struct Request { method: String, path: String, query: String, headers: Vec<(String, String)>, body: String }

impl Request {
    fn header(&self, name: &str) -> &str { self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v) }

    /// Not from a web page: a browser says where a request comes from, and a page that points its own name
    /// at this PC sends that name as the host.
    fn allowed(&self) -> bool {
        let is = |value: &str, any: &[&str]| any.iter().any(|a| value.eq_ignore_ascii_case(a));
        is(self.header("Host"), &["127.0.0.1:17421", "localhost:17421", "127.0.0.1", "localhost"])
            && is(self.header("Origin"), &["", "http://127.0.0.1:17421", "http://localhost:17421"])
            && is(self.header("Sec-Fetch-Site"), &["", "same-origin", "none"])
    }
}

fn read(from: &mut impl Read) -> Option<Request> {
    let mut raw = Vec::new();
    let mut chunk = [0; 4096];
    let mut more = |raw: &mut Vec<u8>| match from.read(&mut chunk) {
        Ok(n @ 1..) if raw.len() + n <= MOST => { raw.extend_from_slice(&chunk[..n]); Some(()) }
        _ => None,
    };
    let head_end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") { break at; }
        more(&mut raw)?;
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut r = Request {
        method, path: path.into(), query: query.into(), body: String::new(),
        headers: lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.into(), v.trim().into())).collect(),
    };
    let length = match r.header("Content-Length") { "" => 0, n => n.parse::<usize>().ok()? };
    while raw.len() - head_end - 4 < length { more(&mut raw)?; }
    r.body = String::from_utf8_lossy(&raw[head_end + 4..][..length]).into_owned();
    Some(r)
}

/// What a request gets instead of its answer.
#[derive(Debug)]
struct Refusal(u16, String);
/// It can't be done now, and why.
impl From<String> for Refusal { fn from(why: String) -> Refusal { Refusal(409, why) } }
impl From<&str> for Refusal { fn from(why: &str) -> Refusal { Refusal(409, why.into()) } }

enum Answer { Json(Value), Png(Vec<u8>) }
impl From<Value> for Answer { fn from(v: Value) -> Answer { Answer::Json(v) } }
type Outcome = Result<Answer, Refusal>;

fn done() -> Outcome { Ok(json!({ "ok": true }).into()) }
fn bad(why: &str) -> Refusal { Refusal(400, why.into()) }

pub fn answer(mut client: TcpStream) -> io::Result<()> {
    client.set_read_timeout(Some(2 * SECOND))?;
    let Some(request) = read(&mut client) else { return Ok(()) };
    let outcome = if request.allowed() { respond(service(), &request) } else { Err(Refusal(403, "forbidden".into())) };
    let (code, kind, body) = match outcome {
        Ok(Answer::Json(v)) => (200, "application/json", v.to_string().into_bytes()),
        Ok(Answer::Png(png)) => (200, "image/png", png),
        Err(Refusal(code, why)) => (code, "application/json", json!({ "ok": false, "error": why }).to_string().into_bytes()),
    };
    let status = match code { 200 => "OK", 400 => "Bad Request", 403 => "Forbidden", 404 => "Not Found", 409 => "Conflict", 503 => "Service Unavailable", _ => "Internal Server Error" };
    client.write_all(format!("HTTP/1.1 {code} {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes())?;
    client.write_all(&body)
}

/// "on" or "off".
fn switch(body: &str) -> Result<bool, Refusal> { match body.trim() { "on" => Ok(true), "off" => Ok(false), _ => Err(bad("Send on or off.")) } }

fn save_flag(s: &Service, name: &str, on: bool) -> Outcome {
    if s.set_flag(name, on) { done() } else { Err(Refusal(500, "RWSM couldn't save the setting.".into())) }
}

fn url_decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let code = || std::str::from_utf8(tail.get(..2)?).ok().filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit())).and_then(|h| u8::from_str_radix(h, 16).ok());
        (rest, _) = match (first, code()) {
            (b'%', Some(byte)) => (&tail[2..], out.push(byte)),
            (b'+', _) => (tail, out.push(b' ')),
            _ => (tail, out.push(*first)),
        };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(s: &'static Service, r: &Request) -> Outcome {
    // One change at a time, while questions are answered in between. The dialog for an app changes nothing.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = (r.method == "POST" && r.path != "/api/dialog/pick-app").then(|| ONE.lock().unwrap_or_else(|e| e.into_inner()));
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/health") => Ok(json!({ "status": "ok", "version": VERSION, "service": "rwsmd" }).into()),
        ("GET", "/api/system") => Ok(host::report(&s.root).0.into()),
        ("GET", "/api/system/storage") => Ok(storage_kind(&s.root).into()),
        ("POST", "/api/diagnostics/export") => {
            let saved = diagnostics::export(&s.root);
            match &saved {
                Some(file) => log::event(&s.root, Level::Info, "rwsm", &format!("diagnostic report saved: {}", file.display())),
                None => log::event(&s.root, Level::Warn, "rwsm", "the diagnostic report couldn't be saved"),
            }
            Ok(json!({ "ok": saved.is_some(), "path": saved.unwrap_or_default().to_string_lossy() }).into())
        }

        ("GET", "/api/setup/plan") => Ok(s.setup.plan_json(&s.storage_notice).into()),
        ("GET", "/api/setup/progress") => Ok(s.setup.to_json().into()),
        ("POST", "/api/setup/begin") => {
            let accepted = serde_json::from_str::<Value>(&r.body).is_ok_and(|b| b["license_accepted"] == true);
            s.setup.begin(accepted).map_err(|e| bad(&e))?;
            done()
        }
        // Only the first boot's part of setup, for a macOS that RWSM can't sign in to.
        ("POST", "/api/setup/repair") => { s.setup.repair().map_err(|e| bad(&e))?; done() }
        ("POST", "/api/setup/storage" | "/api/setup/storage/reset" | "/api/setup/open-existing" | "/api/setup/installer") => set_up_with(s, &r.path),

        ("GET", "/api/vm/status") => Ok(status(s).into()),
        ("GET", "/api/vm/log") => Ok(json!({ "log": s.runtime.qemu_log(16 << 10) }).into()),
        ("POST", "/api/vm/start") => {
            s.opened.fetch_add(1, Relaxed);
            s.runtime.ensure_running().map_err(|e| Refusal(500, e))?;
            Ok(json!({ "ok": true, "state": s.runtime.status().state.name() }).into())
        }
        ("POST", "/api/vm/sleep") => { s.runtime.pause()?; done() }
        ("POST", "/api/vm/stop") => { s.stop_macos().map_err(|e| Refusal(500, e))?; Ok(json!({ "ok": true, "state": "stopped" }).into()) }
        // Done the next time no Mac app is open for a few minutes.
        ("POST", "/api/vm/compact") => { std::fs::write(paths::config(&s.root, "compact-pending"), "asked\n").map_err(|_| "RWSM couldn't save the setting.")?; done() }

        ("GET" | "POST", path) if path.starts_with("/api/settings/") => setting(s, r, &path["/api/settings/".len()..]),
        ("POST", "/api/desktop/open") => {
            let result = wake(s);
            // "fullscreen": the window's Mac mode button, which ends Mac mode with the fullscreen.
            if r.body.trim() == "fullscreen" { s.streamer.open_full_screen(); } else { s.streamer.show_desktop(); }
            result.map_err(|e| Refusal(500, e))?;
            done()
        }

        ("GET", "/api/share") => Ok(json!({ "enabled": s.share.as_ref().is_some_and(|share| share.enabled()), "mac_path": "~/Windows" }).into()),
        ("POST", "/api/share") => {
            let on = switch(&r.body)?;
            let share = s.share.as_ref().ok_or("The Windows drives can't be shared: another program uses RWSM's port for them.")?;
            s.set_flag("share-off", !on);
            share.set_enabled(on);
            s.streamer.set_share(&share.guest_url(), on);
            Ok(json!({ "ok": true, "enabled": on }).into())
        }
        // Finder at the Windows drives in macOS.
        ("POST", "/api/fs/open") => {
            if !s.share.as_ref().is_some_and(|share| share.enabled()) { return Err("Turn on Windows drives in macOS first.".into()); }
            s.runtime.ensure_running()?;
            thread::spawn(move || {
                for _ in 0..60 { if s.streamer.watching() { return s.streamer.show_windows_drives(); } sleep(SECOND); }
            });
            done()
        }

        ("GET", "/api/usb/devices") => Ok(s.usb.to_json().ok_or(Refusal(503, "USB support is unavailable in this runtime.".into()))?.into()),
        ("POST", "/api/usb/attach" | "/api/usb/detach") => {
            let device = usb_device(&r.body).ok_or(bad("Device unavailable. Refresh the list and start macOS."))?;
            s.usb.change(r.path.ends_with("/attach"), &device).inspect_err(|e| log::event(&s.root, Level::Warn, "usb", e))?;
            done()
        }

        ("GET", "/api/update/status") => Ok(s.updater.to_json().into()),
        ("POST", "/api/update/check") => { s.updater.check(); done() }
        ("POST", "/api/update/skip") => { s.updater.skip(r.body.trim())?; done() }
        ("POST", "/api/update/auto") => { s.updater.set_automatic(switch(&r.body)?); done() }
        // The installer replaces RWSM's programs, so macOS is shut down first.
        ("POST", "/api/update/install") => {
            if s.macos27.busy() { return Err("Wait until macOS 27 is built.".into()); }
            if s.busy() { return Err("Wait until setup or the app installation has finished.".into()); }
            if s.runtime.pid() != 0 { s.stop_macos()?; }
            s.updater.install()?;
            done()
        }

        ("GET", "/api/macos27/status") => Ok(s.macos27.status_json().into()),
        ("GET", "/api/macos27/build") => Ok(s.macos27.build_json().into()),
        ("POST", "/api/macos27/license") => {
            // Always this address, Liberator's license on its own page.
            unsafe { ShellExecuteW(null_mut(), w!("open"), w!("https://github.com/nullmoth/liberator/blob/main/LICENSE"), null(), null(), SW_SHOWNORMAL); }
            done()
        }
        ("POST", path) if path.starts_with("/api/macos27/") => macos27(s, &path["/api/macos27/".len()..], &serde_json::from_str(&r.body).unwrap_or_default()),

        ("POST", "/api/dialog/pick-app") => {
            static OPEN: Mutex<()> = Mutex::new(());
            let picked = OPEN.try_lock().ok().and_then(|_open| desktop::pick("Select a macOS Application (.dmg, .pkg, .zip)",
                &[("macOS Apps & Installers (*.dmg;*.pkg;*.zip;*.gz;*.tgz;*.mpkg)", "*.dmg;*.pkg;*.zip;*.gz;*.tgz;*.mpkg"), ("All Files (*.*)", "*.*")]));
            Ok(match picked { Some(file) => json!({ "ok": true, "path": file.to_string_lossy() }), None => cancelled() }.into())
        }
        ("GET", "/api/apps") => Ok(s.apps().to_json().into()),
        ("GET", "/api/apps/icon") => {
            let id = url_decode(r.query.strip_prefix("id=").unwrap_or(""));
            Some(id).filter(|id| safe_bundle_id(id)).and_then(|id| shell::icon_png(&id)).map(Answer::Png).ok_or(Refusal(404, "no icon".into()))
        }
        ("GET", "/api/apps/install/status") => Ok(s.installer.to_json().into()),
        ("POST", "/api/apps/install") => job(s.installer.install(&r.body, true), "Another app is being installed. Try again when it finishes."),
        ("POST", "/api/apps/add-builtin") => job(s.installer.add_builtin(r.body.trim(), true), "RWSM is busy adding another app. Try again when it finishes."),
        ("POST", "/api/apps/launch") => launch(s, &app(s, &r.body)?),
        ("POST", "/api/apps/check") => check(s, &app(s, &r.body)?),
        ("POST", "/api/apps/remove") => remove(s, &app(s, &r.body)?),

        ("GET", "/api/windows") => {
            let mut windows = s.compositor.list();
            // Desktop mode: every Mac app is in the one desktop window, so the open ones are listed too.
            windows.extend(s.streamer.desktop_apps().into_iter().map(|name| json!({ "id": 0, "pid": 0, "title": name, "width": 0, "height": 0, "frames": 0, "desktop": true })));
            Ok(Value::Array(windows).into())
        }
        // For finding problems with Mac windows.
        ("GET", "/api/stream/status") => Ok(s.streamer.status_json().into()),
        ("GET", "/api/stream/latency") => Ok(s.streamer.latency_json().into()),
        ("GET", "/api/stream/windows") => Ok(s.streamer.windows_json().into()),
        ("POST", "/api/stream/dump") => {
            let window: u32 = r.body.trim().parse().map_err(|_| bad("Send a window's number."))?;
            let picture = s.streamer.picture(window).ok_or(Refusal(404, "There is no such window.".into()))?;
            let file = s.root.join(format!("cache\\tmp\\frame-{window}.bmp"));
            std::fs::create_dir_all(file.parent().unwrap()).and_then(|_| std::fs::write(&file, picture)).map_err(|e| Refusal(500, e.to_string()))?;
            Ok(json!({ "ok": true, "path": file.to_string_lossy() }).into())
        }
        _ => Err(Refusal(404, "not_found".into())),
    }
}

fn cancelled() -> Value { json!({ "ok": false, "cancelled": true }) }

fn job(number: Option<u64>, busy: &str) -> Outcome { Ok(json!({ "ok": true, "job": number.ok_or(busy)? }).into()) }

fn storage_kind(root: &Path) -> Value {
    // The disk may be a link to another drive than RWSM's.
    let disk = reims::vm_dir(root, runtime::VM).join("disk.qcow2");
    let place = disk.canonicalize().unwrap_or(root.into()).to_string_lossy().trim_start_matches("\\\\?\\").to_string();
    let drive = storage::drive_of(Path::new(&place));
    let (bus, spins) = storage::drive_facts(&drive);
    json!({ "drive": drive, "bus": bus, "slow": spins == Some(true) })
}

fn status(s: &Service) -> Value {
    let now = s.runtime.status();
    let (cpus, memory) = s.runtime.resources();
    json!({
        "state": if now.state == State::Running && !s.streamer.desktop_ready() { "waiting_for_guest" } else { now.state.name() },
        "pid": now.pid, "working_set_mb": now.working_set_mb, "vcpus": cpus, "ram_mb": memory, "guest_connected": s.streamer.watching(),
        "open_windows": s.streamer.window_count(), "compositor_gpu": s.compositor.gpu_name(),
    })
}

/// Choices in setup that need a dialog, or change where macOS is kept.
fn set_up_with(s: &'static Service, path: &str) -> Outcome {
    let free = |what: &str| {
        let running = path != "/api/setup/installer" && s.runtime.pid() != 0;
        if s.setup.busy() || running || paths::setup_running(&s.root) { Err(Refusal::from(format!("Stop setup before {what}."))) } else { Ok(()) }
    };
    match path {
        "/api/setup/storage/reset" => { free("changing its storage location")?; storage::reset(&s.root)?; }
        "/api/setup/storage" => {
            free("changing its storage location")?;
            let Some(folder) = desktop::pick("Choose a drive or folder for the macOS runtime", &[]) else { return Ok(cancelled().into()) };
            storage::select(&s.root, &folder.join("RWSM-Runtime"))?;
        }
        "/api/setup/installer" => {
            free("choosing another installer")?;
            let kinds = [("macOS offline installer (*-offline-installer.img)", "*-offline-installer.img"), ("Disk images (*.img)", "*.img")];
            let Some(file) = desktop::pick("Choose a macOS offline installer", &kinds) else { return Ok(cancelled().into()) };
            s.setup.choose_installer(&file)?;
        }
        _ => {
            // A runtime RWSM made before, instead of installing macOS.
            free("opening another runtime")?;
            let Some(folder) = desktop::pick("Choose the folder of an existing RWSM macOS runtime (or the RWSM folder it came from)", &[]) else { return Ok(cancelled().into()) };
            let opened = storage::open_existing(&s.root, &folder)?;
            s.note(Level::Info, "setup", &format!("Opened the existing runtime at {}", opened.display()));
            thread::spawn(|| s.runtime.ensure_running());
            return Ok(json!({ "ok": true, "path": opened.to_string_lossy() }).into());
        }
    }
    done()
}

/// Up to these sizes a Mac's screen can be set by hand, ultrawide ones too.
const SCREENS: [&str; 18] = [
    "1280x720", "1600x900", "1920x1080", "2560x1440", "3200x1800", "3840x2160", "1280x800", "1440x900", "1680x1050", "1920x1200", "2560x1600", "2880x1800",
    "3840x2400", "2560x1080", "3440x1440", "3840x1600", "3840x1080", "5120x1440",
];

/// The most processors and memory (MiB) for macOS on a PC with these. Windows keeps 4 GB, or a third.
fn most_resources(cpus: u32, mib: u64) -> (u32, u64) {
    (cpus.clamp(2, 16), mib.saturating_sub((mib / 3).max(4096)).clamp(4096, 65536) / 1024 * 1024)
}

fn setting(s: &'static Service, r: &Request, name: &str) -> Outcome {
    let get = r.method == "GET";
    let on = |on: bool| Ok(json!({ "enabled": on }).into());
    let restart = || Ok(json!({ "ok": true, "restart_needed": s.runtime.pid() != 0 }).into());
    match name {
        "auto-start" if get => on(s.flag(name)),
        "auto-start" => {
            let on = switch(&r.body)?;
            if !desktop::start_with_windows(on) { return Err(Refusal(500, "Windows didn't take the setting.".into())); }
            save_flag(s, name, on).inspect_err(|_| if on { desktop::start_with_windows(false); })
        }
        "idle-shutdown" if get => Ok(json!({ "enabled": s.flag(name), "host_mib": host::memory().0 >> 20 }).into()),
        "idle-shutdown" => save_flag(s, name, switch(&r.body)?),
        "quit-on-close" if get => on(s.flag(name)),
        "quit-on-close" => save_flag(s, name, switch(&r.body)?),
        "start-menu-folder" if get => on(s.flag(name)),
        "start-menu-folder" => {
            let answer = save_flag(s, name, switch(&r.body)?)?;
            let apps = s.apps().apps().to_vec();
            thread::spawn(move || for app in apps { shell::remove_shortcuts(&app.name, &app.id); shell::create_shortcuts(&app.name, &app.id); });
            Ok(answer)
        }
        "desktop-mode" if get => on(s.streamer.desktop_mode()),
        "desktop-mode" => { s.streamer.set_desktop_mode(switch(&r.body)?); done() }
        "ui-scale" if get => Ok(json!({
            "setting": desktop::ui_scale_setting(s), "scale": (s.compositor.scale() * 100.0).round() as u32, "windows": desktop::windows_scale(),
        }).into()),
        "ui-scale" => {
            let want = r.body.trim();
            if want != "auto" && !want.parse::<u32>().is_ok_and(|p| (100..=300).contains(&p) && p % 25 == 0) { return Err(bad("Choose a size from 100 to 300 %.")); }
            let file = paths::config(&s.root, name);
            std::fs::create_dir_all(file.parent().unwrap()).and_then(|_| std::fs::write(file, format!("{want}\n"))).map_err(|e| Refusal(500, e.to_string()))?;
            desktop::apply_ui_scale(s);
            done()
        }
        "resources" => {
            let (host_cpus, host_mib) = (unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }, host::memory().0 >> 20);
            let (max_cpus, max_mib) = most_resources(host_cpus, host_mib);
            if get {
                let (cpus, memory) = s.runtime.resources();
                return Ok(json!({ "cpus": cpus, "memory_mib": memory, "host_cpus": host_cpus, "host_mib": host_mib, "max_cpus": max_cpus, "max_mib": max_mib,
                    "running": s.runtime.pid() != 0 }).into());
            }
            let mut numbers = r.body.split_whitespace().map(|n| n.parse().unwrap_or(0u64));
            let (cpus, mib) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
            if !(2..=max_cpus as u64).contains(&cpus) { return Err(bad(&format!("Choose between 2 and {max_cpus} CPU cores."))); }
            if !(4096..=max_mib).contains(&mib) { return Err(bad(&format!("Choose between 4 GB and {} GB of memory.", max_mib / 1024))); }
            s.runtime.set_resources(cpus as u32, mib / 256 * 256).map_err(|e| bad(&e))?;
            restart()
        }
        "display" if get => {
            let (w, h) = screen_size();
            Ok(json!({ "resolution": s.runtime.resolution(), "native_mode": s.runtime.follows_windows_screen(), "host_width": w, "host_height": h }).into())
        }
        "display" => {
            let want = r.body.trim();
            if want != "native" && !SCREENS.contains(&want) { return Err(bad("Choose a supported aspect ratio and screen size.")); }
            s.runtime.set_resolution(want).map_err(|e| bad(&e))?;
            restart()
        }
        "graphics" if get => {
            let installed = s.runtime.installed();
            let losses = std::fs::read_to_string(paths::config(&s.root, "gpu-lost")).unwrap_or_default();
            Ok(json!({
                "installed": installed, "mode": if installed { s.runtime.graphics() } else { graphics::GPU.into() }, "macos27": installed && s.runtime.is_macos27(),
                "fallback": paths::saved(&s.root, "graphics-fallback.json"), "gpu_lost": losses.split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0),
                "gpu": s.gpu().name, "vram_mb": s.gpu().vram >> 20, "hint": graphics::memory_hint(s.gpu().vendor_id, s.gpu().vram).unwrap_or_default(),
            }).into())
        }
        "graphics" => {
            let want = [graphics::COMPATIBLE, graphics::GPU].into_iter().find(|m| r.body.contains(m)).ok_or(bad("Choose GPU acceleration or compatible graphics."))?;
            let was_running = s.runtime.pid() != 0;
            s.runtime.set_graphics(want, &|| s.ask_macos_to_stop()).map_err(|e| bad(&e))?;
            if want == graphics::GPU { s.set_flag("gpu-lost", false); }
            if was_running { thread::spawn(|| s.runtime.ensure_running()); }
            Ok(json!({ "ok": true, "mode": want }).into())
        }
        _ => Err(Refusal(404, "not_found".into())),
    }
}

/// "<bus> <address> <product> [<vendor>]"; Apple's without a vendor.
fn usb_device(body: &str) -> Option<Value> {
    let numbers = body.split_whitespace().map(|n| n.parse::<u16>().ok()).collect::<Option<Vec<_>>>()?;
    let (bus, address, product, vendor) = match numbers[..] { [b, a, p] => (b, a, p, 0x05ac), [b, a, p, v] => (b, a, p, v), _ => return None };
    (bus <= 255 && address <= 255).then(|| json!({ "bus": bus, "address": address, "product": product, "vendor": vendor }))
}

fn macos27(s: &'static Service, what: &str, body: &Value) -> Outcome {
    let confirmed = body["confirm"] == true;
    match what {
        "check" => s.macos27.check_26(false)?,
        "remove-26" if !confirmed => return Err("Confirm the removal first.".into()),
        "remove-26" => s.macos27.check_26(true)?,
        "switch" | "apps" | "build" => {
            // The user has read in Settings what it does and accepted Liberator's license.
            if what == "build" && !(confirmed && body["license"] == true) { return Err("Confirm the build and accept Liberator's license first.".into()); }
            if what == "switch" && !(confirmed && (body["to"] == "26" || body["to"] == "27")) { return Err("Confirm which macOS to start first.".into()); }
            if s.setup.busy() || s.installer.busy() || paths::setup_running(&s.root) { return Err("Wait until setup or the app installation has finished.".into()); }
            if s.macos27.checking() { return Err("Wait until the macOS 27 check has finished.".into()); }
            match what { "build" => s.macos27.build()?, "apps" => s.macos27.bring_apps()?, _ => s.macos27.switch(body["to"] == "26")? }
        }
        _ => return Err(Refusal(404, "not_found".into())),
    }
    done()
}

// ---- apps

fn app(s: &Service, id: &str) -> Result<App, Refusal> { s.apps().find(id.trim()).cloned().ok_or(Refusal(404, "App not found".into())) }

/// Starts macOS or lets it go on. The windows are read anew only then: on every launch, each open one flickered.
fn wake(s: &Service) -> Result<(), String> {
    s.opened.fetch_add(1, Relaxed);
    s.launched_at.store(win::ticks(), Relaxed);
    let was_running = s.runtime.status().state == State::Running;
    let result = s.runtime.ensure_running();
    if !was_running || !s.streamer.watching() { s.streamer.kick(); }
    result
}

/// Opens an app; its windows then come up on the Windows desktop. macOS may still be booting, so it is tried
/// again in the background and this answers at once.
fn launch(s: &'static Service, app: &App) -> Outcome {
    if let Err(e) = wake(s) { log::event(&s.root, Level::Error, "runtime", &format!("macOS didn't start for {}: {e}", app.name)); }
    let sent = s.streamer.launch_app(&app.id, &app.bundle_path);
    if let Err(e) = &sent {
        log::event(&s.root, Level::Warn, "apps", &format!("{} ({}) didn't open at once, trying again: {e}", app.name, app.id));
        let app = app.clone();
        thread::spawn(move || for _ in 0..60 {
            if s.streamer.launch_app(&app.id, &app.bundle_path).is_ok() { return; }
            sleep(3 * SECOND);
        });
    }
    // With less, macOS runs out of memory while Xcode indexes or builds, and Xcode quits.
    let hint = if app.id == "com.apple.dt.Xcode" && s.runtime.resources().1 < 8192 {
        "Xcode works best with at least 8 GB of memory for macOS. You can change this in Settings > Resources."
    } else { "" };
    Ok(json!({ "ok": true, "hint": hint, "dispatched": sent.is_ok(), "runtime_state": s.runtime.status().state.name() }).into())
}

/// `bringing`: apps are being copied from macOS 26 to 27.
fn no_window_text(name: &str, reason: &str, detail: &str, bringing: bool) -> String {
    match reason {
        "running" if detail == "menu-bar" => format!("{name} is running in the macOS menu bar (it has no window)."),
        "arm64" => format!("{name} is built only for Apple silicon Macs and can't run in RWSM's macOS. Download its Intel or Universal version instead \
            (for Visual Studio Code: \"Intel chip\" or \"Universal\" on its download page)."),
        "needs-macos" => format!("{name} needs a newer macOS ({}) than RWSM's runtime has.", detail.split(' ').next().unwrap_or("")),
        "crashed" => format!("{name} quit while starting ({detail}). It may need hardware or a macOS feature RWSM's runtime doesn't have."),
        "damaged" => format!("{name} looks damaged ({detail}). Try adding it again from a fresh download."),
        "missing" if bringing => format!("{name} isn't in macOS 27 yet. RWSM is bringing your apps over from macOS 26; Settings > macOS shows how far it is."),
        "missing" => format!("{name} is no longer installed in macOS. Add it again."),
        "unknown" => format!("{name} didn't open a window. It may still be starting; try opening it again."),
        _ => String::new(),
    }
}

/// Why an app that was opened shows no window.
fn check(s: &Service, app: &App) -> Outcome {
    let found = s.streamer.check_app(&app.bundle_path).unwrap_or_default();
    let (reason, detail) = found.split_once(' ').unwrap_or((&found, ""));
    let message = no_window_text(&app.name, reason, detail, s.macos27.busy() && s.runtime.is_macos27());
    if !message.is_empty() && reason != "running" { log::event(&s.root, Level::Warn, "apps", &format!("{reason}: {message} [{detail}]")); }
    Ok(json!({ "ok": true, "reason": reason, "message": message }).into())
}

/// Takes an app off the library, and out of macOS when it was added there. Apps that ship with macOS stay in it.
fn remove(s: &'static Service, app: &App) -> Outcome {
    shell::remove_shortcuts(&app.name, &app.id);
    let path = &app.bundle_path;
    if !app.id.starts_with("com.apple.") && path.starts_with("/Applications/") && guest::is_app_path(path) {
        let command = format!("pkill -f {}; sudo rm -rf {}", guest::shell_quote(&format!("{path}/Contents/MacOS/")), guest::shell_quote(path));
        thread::spawn(move || s.streamer.quick(&command, 60));
    }
    let icon = shell::icon_file(&app.id);
    let _ = std::fs::remove_file(&icon);
    let _ = std::fs::remove_file(icon.with_extension("png"));
    let mut apps = s.apps();
    let removed = apps.remove(&app.id);
    // Off for good: looking for new apps mustn't bring it back.
    if removed {
        let _ = std::fs::OpenOptions::new().append(true).create(true).open(paths::config(&s.root, "hidden-apps.txt")).and_then(|mut f| writeln!(f, "{}", app.id));
    }
    Ok(json!({ "ok": removed }).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str) -> Option<Request> { read(&mut text.as_bytes()) }

    #[test]
    fn reads_requests() {
        let r = request("POST /api/x?id=a%20b HTTP/1.1\r\nhost: 127.0.0.1:17421\r\nContent-Length: 4\r\n\r\nü 1more").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), r.query.as_str(), r.body.as_str()), ("POST", "/api/x", "id=a%20b", "ü 1"));
        assert!(request("GET / HTTP/1.1\r\nHost: localhost").is_none());
        assert!(request("POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nshort").is_none());
        assert!(request("POST / HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n").is_none());
        assert!(request(&format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MOST))).is_none());
        assert_eq!(url_decode("com.a%2Bb+c%zz%4"), "com.a+b c%zz%4");
    }

    #[test]
    fn refuses_web_pages() {
        let allowed = |headers: &str| request(&format!("GET / HTTP/1.1\r\n{headers}\r\n\r\n")).unwrap().allowed();
        for yes in ["Host: 127.0.0.1:17421", "HOST: LocalHost", "Host: localhost:17421\r\nOrigin: http://localhost:17421\r\nSec-Fetch-Site: same-origin"] { assert!(allowed(yes), "{yes}"); }
        for no in ["Accept: */*", "Host: evil.example:17421", "Host: 127.0.0.1:17421\r\nOrigin: https://evil.example", "Host: 127.0.0.1:17421\r\nOrigin: null",
            "Host: localhost\r\nSec-Fetch-Site: cross-site", "Host: 127.0.0.1:80"] { assert!(!allowed(no), "{no}"); }
    }

    #[test]
    fn judges_what_is_asked_for() {
        assert_eq!((most_resources(16, 32768), most_resources(1, 2048), most_resources(64, 1 << 20)), ((16, 21504), (2, 4096), (16, 65536)));
        assert_eq!(usb_device("1 2 4776\n").unwrap()["vendor"], 0x05ac);
        assert_eq!(usb_device("1 2 3 32903").unwrap()["vendor"], 32903);
        for no in ["", "1 2", "300 2 3", "1 2 3 4 5", "1 2 70000", "1 2 x"] { assert!(usb_device(no).is_none(), "{no}"); }
        assert!(switch("on\n").unwrap() && !switch("off").unwrap() && switch("yes").is_err());
        assert!(no_window_text("X", "needs-macos", "27.0 26.7", false).contains("(27.0)") && no_window_text("X", "running", "", false).is_empty());
    }
}
