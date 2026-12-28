//! rwsm.exe: RWSM from the command line.
use std::path::Path;
use std::process::exit;
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use rwsm_runtime::apps::{self, App, Registry};
use rwsm_runtime::compositor::{Compositor, Kind, Rect};
use rwsm_runtime::{host, paths, qmp, service_port, shell, win};

const USAGE: &str = "RWSM — Windows Subsystem for macOS (CLI)
Usage:
  rwsm doctor              Probe WHPX, Vulkan/GPU, storage, and host readiness
  rwsm inspect <path>      Inspect a macOS .app bundle or Mach-O binary
  rwsm apps                List registered macOS applications
  rwsm import <path>       Import a macOS .app/.dmg/.pkg and create Start Menu shortcut
  rwsm relink-shortcuts    Make every app's Start menu and Desktop shortcuts again
  rwsm register-shell      Register .dmg, .pkg, .app double-click handlers in Windows
  rwsm bench               Measure how fast whole and partial frames reach the screen
  rwsm compositor-verify   Show a test window drawn by the graphics card
Dev aids:
  rwsm qmp <json>...  qmp-status  qmp-type <text>  qmp-dump <file.bmp>  qmp-reset-hold <key+key> <seconds>
  rwsm snap-manager <file.bmp>  hide-runtime-windows
";

type Outcome = Result<(), String>;

fn main() {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args[..] {
        ["doctor"] => {
            let (report, ready) = host::report(paths::root());
            println!("{report:#}");
            exit(!ready as i32)
        }
        ["inspect", path] => inspect(path),
        ["apps"] => { println!("{:#}", Registry::default().to_json()); Ok(()) }
        ["import" | "open", path] => import(path),
        ["relink-shortcuts"] => { relink(); Ok(()) }
        ["register-shell"] => shell::register_file_types()
            .inspect(|_| println!("Registered Windows Explorer double-click handlers for .dmg, .pkg, and .app (HKCU).")),
        ["bench"] => bench(),
        ["compositor-verify"] => verify_compositor(),
        ["qmp", ref commands @ ..] if !commands.is_empty() => run_qmp(commands),
        ["qmp-status"] => run_qmp(&[r#"{"execute":"query-status"}"#]),
        ["qmp-type", text] => type_text(text),
        ["qmp-dump", file] => dump(file),
        ["qmp-reset-hold", combo, seconds] => reset_hold(combo, seconds),
        ["snap-manager", file] => snap_manager(file),
        ["hide-runtime-windows"] => { hide_runtime_windows(); Ok(()) }
        [] => { print!("{USAGE}"); Ok(()) }
        _ => { print!("{USAGE}"); exit(1) }
    };
    if let Err(e) = outcome {
        eprintln!("Error: {e}");
        exit(1);
    }
}

fn start_compositor() -> Result<Arc<Compositor>, String> {
    let compositor = Arc::new(Compositor::new());
    compositor.start(Arc::new(())).map_err(|e| format!("Compositor start failed: {e}"))?;
    Ok(compositor)
}

fn bench() -> Outcome {
    const FRAMES: usize = 120;
    let compositor = start_compositor()?;
    println!("Benchmarking DirectComposition on {} (1920x1080, {FRAMES} frames)...", compositor.gpu_name());
    compositor.show(1, 0, Kind::Plain, "RWSM benchmark", Rect { x: 50, y: 50, w: 1920, h: 1080 }, true);
    let mut pixels = vec![0x80; 1920 * 1080 * 4];
    for (name, dirty) in [("Full-frame 1080p ", None), ("Dirty-rect 128x64", Some(Rect { x: 100, y: 100, w: 128, h: 64 }))] {
        // The window opens on its own thread.
        if !(0..100).any(|_| { sleep(Duration::from_millis(10)); compositor.present(1, 1920, 1080, &pixels, None) }) {
            return Err("the test window can't be drawn".into());
        }
        let mut times: Vec<f64> = (0..FRAMES).filter_map(|n| {
            pixels[(100 * 1920 + 100) * 4..][..64].fill(n as u8);
            let start = Instant::now();
            compositor.present(1, 1920, 1080, &pixels, dirty).then(|| start.elapsed().as_secs_f64() * 1e6)
        }).collect();
        if times.len() < FRAMES { return Err(format!("only {} of {FRAMES} frames were drawn", times.len())); }
        times.sort_by(f64::total_cmp);
        let average = times.iter().sum::<f64>() / FRAMES as f64;
        println!("  {name}: avg={average:.1} us, p50={:.1} us, p99={:.1} us ({:.0} FPS)", times[FRAMES / 2], times[FRAMES * 99 / 100], 1e6 / average);
    }
    compositor.stop();
    Ok(())
}

fn verify_compositor() -> Outcome {
    let compositor = start_compositor()?;
    println!("DirectComposition initialized on GPU: {}", compositor.gpu_name());
    compositor.show(1001, 0, Kind::Plain, "RWSM DirectComposition Hardware Surface Check", Rect { x: 120, y: 120, w: 640, h: 360 }, true);
    let pixels: Vec<u8> = (0..360).flat_map(|y| (0..640).flat_map(move |x| [(x * 255 / 640) as u8, (y * 255 / 360) as u8, 48, 255])).collect();
    let presented = (0..100).any(|_| { sleep(Duration::from_millis(10)); compositor.present(1001, 640, 360, &pixels, None) });
    println!("Presented hardware frame: {} | Active windows: {}", if presented { "OK" } else { "FAIL" }, compositor.list().len());
    sleep(Duration::from_millis(250));
    compositor.stop();
    if presented { Ok(()) } else { Err("no frame was drawn".into()) }
}

fn inspect(path: &str) -> Outcome {
    let app = apps::inspect(Path::new(path))?;
    println!("Name:       {}\nBundle ID:  {}\nVersion:    {}\nMin macOS:  {}\nArch:       {}\nARM64 JIT:  {}\nExecutable: {}",
        app.name, app.id, app.version, app.min_macos, app.arch.name(),
        if app.arch == apps::Arch::Arm64 { "required" } else { "native x86_64" }, app.executable_path);
    Ok(())
}

fn link(app: &App) -> Option<String> {
    let icon = shell::icon_file(&app.id);
    if let (false, Some(icns)) = (icon.exists(), &app.icon_path) { let _ = shell::icns_to_ico(icns, &icon); }
    shell::create_shortcuts(&app.name, &app.id).map(|link| link.display().to_string())
}

fn import(path: &str) -> Outcome {
    let app = Registry::default().import(path)?;
    let _ = std::fs::remove_file(shell::icon_file(&app.id));   // the new version's own
    println!("Imported: {} ({}) [{}]", app.name, app.id, app.arch.name());
    println!("Start Menu: {}", link(&app).ok_or("the shortcuts couldn't be made")?);
    Ok(())
}

fn relink() {
    for app in Registry::default().apps() {
        shell::remove_shortcuts(&app.name, &app.id);
        match link(app) {
            Some(link) => println!("linked  {}  {link}", app.name),
            None => println!("FAILED  {}", app.name),
        }
    }
}

const REPLY: Duration = Duration::from_secs(5);

fn run_qmp(commands: &[&str]) -> Outcome {
    let mut outcome = Ok(());
    for command in commands {
        match qmp::Client::default().execute(command, REPLY) {
            Ok(reply) => println!("{reply}"),
            Err(e) if e.is_empty() => outcome = Err("QEMU can't be reached".into()),
            Err(e) => outcome = Err(e),
        }
        sleep(Duration::from_millis(60));
    }
    outcome
}

fn type_text(text: &str) -> Outcome {
    let qmp = qmp::Client::default();
    let pace = Duration::from_millis(12);
    qmp.combo(&["ctrl", "c"], Duration::from_millis(40));   // drops a half-typed line
    sleep(Duration::from_millis(200));
    if !qmp.type_text(&format!("{text}\n"), pace, pace) { return Err("typing into macOS failed".into()); }
    println!("Cleared prompt and typed command into guest via AF_UNIX QMP.");
    Ok(())
}

fn dump(file: &str) -> Outcome {
    let folder = paths::root().join("cache\\tmp");
    let ppm = folder.join("cli_screendump.ppm");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    qmp::Client::default().screendump(&ppm).map_err(|e| format!("QMP screendump failed: {e}"))?;
    let bmp = std::fs::read(&ppm).ok().and_then(|p| qmp::ppm_to_bmp(&p)).ok_or("PPM -> BMP conversion failed")?;
    std::fs::write(file, &bmp).map_err(|e| e.to_string())?;
    println!("Captured headless setup frame to {file} ({} bytes)", bmp.len());
    Ok(())
}

/// Restarts the runtime with these keys down while its firmware starts, e.g. "meta_l+r" for Recovery.
fn reset_hold(combo: &str, seconds: &str) -> Outcome {
    let hold = seconds.parse().ok().and_then(|s| Duration::try_from_secs_f64(s).ok()).ok_or("the seconds aren't a number")?;
    let qmp = qmp::Client::default();
    let keys: Vec<_> = combo.split('+').map(|k| format!(r#"{{"type":"qcode","data":"{k}"}}"#)).collect();
    let press = format!(r#"{{"execute":"send-key","arguments":{{"keys":[{}],"hold-time":250}}}}"#, keys.join(","));
    qmp.execute(r#"{"execute":"system_reset"}"#, REPLY)?;
    let start = Instant::now();
    let mut presses = 0;
    while start.elapsed() < hold {
        let _ = qmp.execute(&press, Duration::from_millis(1500));
        presses += 1;
    }
    println!("reset, held {combo} ({presses} presses)");
    Ok(())
}

/// A picture of RWSM's window, as it is on the screen.
fn snap_manager(file: &str) -> Outcome {
    let window = win::manager_window();
    if window.is_null() { return Err("RWSM window not found".into()); }
    let mut r = RECT::default();
    unsafe {
        ShowWindow(window, SW_RESTORE);
        SetForegroundWindow(window);
        sleep(Duration::from_millis(500));
        GetWindowRect(window, &mut r);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut picture = qmp::bmp_header(w as usize, h as usize);
        let info: BITMAPINFO = BITMAPINFO { bmiHeader: picture.as_ptr().add(14).cast::<BITMAPINFOHEADER>().read_unaligned(), ..Default::default() };
        let mut pixels = vec![0u8; (w as usize * 3).next_multiple_of(4) * h as usize];
        let screen = GetDC(null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(memory, bitmap);
        BitBlt(memory, 0, 0, w, h, screen, r.left, r.top, SRCCOPY);
        SelectObject(memory, old);
        GetDIBits(memory, bitmap, 0, h as u32, pixels.as_mut_ptr().cast(), &raw const info as *mut _, DIB_RGB_COLORS);
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(null_mut(), screen);
        picture.append(&mut pixels);
        std::fs::write(file, picture).map_err(|e| e.to_string())?;
        println!("{w}x{h}");
    }
    Ok(())
}

/// Moves QEMU's windows off the screen and out of the taskbar. Hiding them stops the guest's display.
fn hide_runtime_windows() {
    unsafe extern "system" fn hide(window: HWND, found: LPARAM) -> BOOL {
        let (pids, hidden) = unsafe { &mut *(found as *mut (Vec<u32>, u32)) };
        let (mut pid, mut class, mut r) = (0, [0; 64], RECT::default());
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            GetClassNameW(window, class.as_mut_ptr(), 64);
            if !pids.contains(&pid) || ["IME", "MSCTFIME UI"].contains(&win::from_wide(&class).as_str()) { return 1; }
            let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(window, GWL_EXSTYLE, ((style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) & !WS_EX_APPWINDOW) as isize);
            GetWindowRect(window, &mut r);
            SetWindowPos(window, HWND_BOTTOM, -32000, -32000, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED);
        }
        *hidden += 1;
        1
    }
    let pids: Vec<u32> = service_port::processes().into_iter().filter(|(_, name)| name.eq_ignore_ascii_case("qemu-system-x86_64.exe")).map(|(pid, _)| pid).collect();
    let mut found = (pids, 0u32);
    unsafe { EnumWindows(Some(hide), &raw mut found as LPARAM); }
    println!("Hidden {} runtime window(s) across {} runtime process(es).", found.1, found.0.len());
}
