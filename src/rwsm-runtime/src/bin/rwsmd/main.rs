//! RWSM's service. It owns the macOS runtime and everything that shows Mac apps in Windows, and answers
//! RWSM's window, command line and shortcuts on 127.0.0.1:17421 (requests.rs).
mod desktop;
mod requests;
mod upkeep;

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{exit, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, Thread};
use std::time::Duration;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList, GetConsoleWindow, SetConsoleCtrlHandler};
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
use rwsm_runtime::apps::Registry;
use rwsm_runtime::compositor::Compositor;
use rwsm_runtime::host::{self, Gpu};
use rwsm_runtime::installer::Installer;
use rwsm_runtime::log::{self, Level};
use rwsm_runtime::macos27::Macos27;
use rwsm_runtime::runtime::Runtime;
use rwsm_runtime::service_port::{self, SERVICE_PORT};
use rwsm_runtime::setup::Setup;
use rwsm_runtime::streamer::Streamer;
use rwsm_runtime::updater::Updater;
use rwsm_runtime::usb::Usb;
use rwsm_runtime::webdav::Share;
use rwsm_runtime::{child, clipboard, diagnostics, paths, reims, shell, ssh, storage, win};

const SHARE_PORT: u16 = 17422;

pub struct Service {
    pub root: PathBuf,
    pub runtime: Arc<Runtime>,
    pub setup: Arc<Setup>,
    pub compositor: Arc<Compositor>,
    pub streamer: Arc<Streamer>,
    pub apps: Arc<Mutex<Registry>>,
    pub installer: Arc<Installer>,
    pub macos27: Arc<Macos27>,
    pub updater: Arc<Updater>,
    pub usb: Usb,
    /// The Windows drives in macOS. None when their port is taken.
    pub share: Option<Arc<Share>>,
    /// What the user has to know about the storage since the start.
    pub storage_notice: String,
    /// How often the user started macOS or an app: compacting the disk gives way to that.
    pub opened: AtomicU64,
    /// When an app or the Mac desktop was last asked for and shows no window yet (win::ticks), else 0.
    pub launched_at: AtomicU64,
    /// Looking for new apps in macOS.
    pub scanning: AtomicBool,
    gpu: OnceLock<Gpu>,
}

static SERVICE: OnceLock<Service> = OnceLock::new();
pub fn service() -> &'static Service { SERVICE.get().expect("the service is made before its threads") }

impl Service {
    pub fn apps(&self) -> MutexGuard<'_, Registry> { self.apps.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn gpu(&self) -> &Gpu { self.gpu.get_or_init(host::probe_gpu) }

    /// A setting kept as a file that is there or not.
    pub fn flag(&self, name: &str) -> bool { paths::config(&self.root, name).exists() }
    pub fn set_flag(&self, name: &str, on: bool) -> bool {
        let file = paths::config(&self.root, name);
        let _ = std::fs::create_dir_all(file.parent().unwrap());
        if on { std::fs::write(file, "on\n").is_ok() } else { std::fs::remove_file(&file).is_ok() || !file.exists() }
    }

    /// Setup, an app being added or macOS 27 being built needs macOS as it is.
    pub fn busy(&self) -> bool { self.setup.busy() || self.installer.busy() || self.macos27.busy() || paths::setup_running(&self.root) }

    /// As a Mac shuts down, over SSH first: the power button alone can wait on an unsaved document's
    /// question that nobody sees, until QEMU is ended by force while macOS writes its disk.
    pub fn ask_macos_to_stop(&self) { if self.streamer.watching() { self.streamer.quick("sudo shutdown -h now", 5); } }
    pub fn stop_macos(&self) -> Result<(), String> {
        self.ask_macos_to_stop();
        self.runtime.shutdown()
    }
    pub fn note(&self, level: Level, area: &str, text: &str) { log::both(&self.root, "runtime.log", level, area, text); }
}

/// Runs this again and again, this long apart. A failure in it is logged and doesn't end it.
pub fn every(pause: Duration, mut work: impl FnMut() + Send + 'static) {
    thread::spawn(move || loop {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut work));
        thread::sleep(pause);
    });
}

pub fn open_manager() {
    let bin = win::exe_dir();
    let _ = Command::new(bin.join("RwsmManager.exe")).current_dir(bin).spawn();
}

/// Started by itself from Explorer: a double click, or an old taskbar pin of a Mac window. Its console
/// window mustn't stay on screen.
fn started_from_explorer() -> bool {
    unsafe {
        let console: HWND = GetConsoleWindow();
        !console.is_null() && IsWindowVisible(console) != 0 && GetConsoleProcessList([0; 4].as_mut_ptr(), 4) == 1
    }
}

static MAIN: OnceLock<Thread> = OnceLock::new();
static ENDING: AtomicBool = AtomicBool::new(false);
unsafe extern "system" fn on_console_close(_: u32) -> i32 {
    ENDING.store(true, Relaxed);
    if let Some(main) = MAIN.get() { main.unpark(); }
    1
}

/// A secret that is made once per PC and is the only way to the shared drives.
fn share_token(root: &std::path::Path) -> String {
    let file = paths::config(root, "share-token");
    let saved = std::fs::read_to_string(&file).unwrap_or_default().trim().to_string();
    if saved.len() == 32 && saved.bytes().all(|c| c.is_ascii_hexdigit()) { return saved; }
    let token = win::random_text("0123456789abcdef", 32);
    let _ = std::fs::write(file, format!("{token}\n"));
    token
}

fn main() {
    let _ = MAIN.set(thread::current());
    unsafe { SetConsoleCtrlHandler(Some(on_console_close), 1); }
    if !child::own_children() { exit(1); }
    if started_from_explorer() {
        if service_port::service_listening() { return open_manager(); }
        unsafe { FreeConsole(); }
    }
    let root = paths::root().to_path_buf();
    // Held before anything is started: two services would fight over one macOS.
    let listener = ssh::bind_exclusive(SERVICE_PORT).unwrap_or_else(|e| {
        let why = service_port::port_conflict().unwrap_or(format!("RWSM's service can't use port {SERVICE_PORT}: {e}"));
        eprintln!("[rwsmd] {why}");
        log::event(&root, Level::Warn, "rwsm", &why);
        exit(1)
    });
    // A storage link whose folder is gone breaks everything that reads those folders.
    let storage_notice = storage::repair(&root);
    if let Some(notice) = &storage_notice { log::both(&root, "runtime.log", Level::Warn, "storage", notice); }
    diagnostics::log_crashes(&root);
    // Asking the GPU takes a moment.
    let place = root.clone();
    thread::spawn(move || {
        let summary = diagnostics::summary(&place);
        let _ = std::fs::write(place.join("logs\\system.txt"), format!("Written at {} when RWSM started.\n\n{summary}", log::timestamp()));
        log::event(&place, Level::Info, "rwsm", &format!("======== RWSM started ========\n{summary}"));
    });
    // New installations have their own list of VMs, so that another copy's rwsm-default isn't in the way
    // or controlled by mistake. Older ones stay on the shared one.
    if std::env::var_os("REIMS_CTL_CONFIG_DIR").is_none() && reims::has_own_list(&root) {
        let config = reims::own_config(&root);
        if let Err(e) = std::fs::create_dir_all(&config) {
            log::event(&root, Level::Error, "rwsm", &format!("RWSM's folder can't be written to: {}: {e}", config.display()));
            exit(1);
        }
        std::env::set_var("REIMS_CTL_CONFIG_DIR", config);
    }

    let runtime = Arc::new(Runtime::new(&root));
    let compositor = Arc::new(Compositor::new());
    let streamer = Streamer::new(root.clone(), compositor.clone());
    let apps = Arc::new(Mutex::new(Registry::default()));
    let share = Share::start(SHARE_PORT, &share_token(&root))
        .inspect_err(|e| log::event(&root, Level::Warn, "rwsm", &format!("the Windows drives aren't shared with macOS: {e}"))).ok();
    let s = SERVICE.get_or_init(|| Service {
        setup: Setup::new(&root, runtime.clone()),
        installer: Installer::new(&root, runtime.clone(), streamer.clone(), apps.clone()),
        macos27: Macos27::new(&root, runtime.clone(), streamer.watching_flag()),
        updater: Updater::new(&root),
        usb: Usb::new(&root),
        storage_notice: storage_notice.unwrap_or_default(),
        opened: 0.into(), launched_at: 0.into(), scanning: false.into(), gpu: OnceLock::new(),
        root, runtime, compositor, streamer, apps, share,
    });

    match s.compositor.start(s.streamer.clone()) {
        Ok(()) => println!("[rwsmd] DirectComposition compositor ready on {}", s.compositor.gpu_name()),
        Err(e) => log::event(&s.root, Level::Error, "rwsm", &format!("Mac app windows can't be shown: {e}")),
    }
    // After the compositor, which makes this process see each screen's real scale.
    desktop::apply_ui_scale(s);
    clipboard::watch(|text| service().streamer.set_clipboard(text));
    s.streamer.on_clipboard(|text| { clipboard::set_text(&text); });
    s.streamer.start();
    if let Some(share) = &s.share {
        share.set_enabled(!s.flag("share-off"));
        s.streamer.set_share(&share.guest_url(), share.enabled());
    }
    if let Err(e) = shell::register_file_types() { log::event(&s.root, Level::Warn, "rwsm", &e); }
    desktop::start_with_windows(s.flag("auto-start"));
    desktop::start();
    upkeep::start();

    println!("[rwsmd] RWSM's service listens on http://127.0.0.1:{SERVICE_PORT}");
    thread::spawn(move || serve(listener));
    while !ENDING.load(Relaxed) { thread::park(); }
    s.streamer.stop();
    s.compositor.stop();
    log::event(&s.root, Level::Info, "rwsm", "RWSM stopped");
    exit(0);   // the other threads never end
}

fn serve(listener: TcpListener) {
    for client in listener.incoming() {
        match client {
            Ok(client) => { thread::spawn(move || { let _ = requests::answer(client); }); }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}
