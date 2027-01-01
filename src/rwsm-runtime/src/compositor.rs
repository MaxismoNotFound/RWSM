//! The Mac apps' windows on the Windows desktop. Each is a borderless window that the graphics card
//! draws (Direct3D 11 and DirectComposition) from the pixels the streamer cuts out of macOS's screen;
//! what the user does to it goes back to the streamer in points of the Mac window.
//!
//! The windows live on a thread of their own. `state` is never locked while Windows is asked to move,
//! show or close one: that sends messages, which come back into `message` and lock it.
use crate::{shell, win};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use windows::core::Interface;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation as com;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{MK_LBUTTON, MK_MBUTTON, MK_RBUTTON};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Input::Ime::ImmAssociateContext;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// With a Windows frame and title bar (checks and benchmarks).
    Plain,
    /// macOS draws the title bar; the outline, the shadow and the corners are Windows'.
    App,
    /// A menu or popover: in front, and never takes the focus.
    Menu,
    /// The whole macOS screen, scaled to fit an ordinary Windows window.
    Desktop,
}

/// What the user does to a window. Points are the runtime's, inside the window.
#[allow(unused_variables)]
pub trait Events: Send + Sync + 'static {
    fn key(&self, id: u64, vk: u32, down: bool, repeat: bool) {}
    fn mouse_move(&self, id: u64, x: i32, y: i32) {}
    /// Button 0 is the left one, 1 the right one, 2 the middle one.
    fn button(&self, id: u64, button: u32, x: i32, y: i32, down: bool) {}
    fn scroll(&self, id: u64, x: i32, y: i32, sideways: f32, up: f32) {}
    fn close(&self, id: u64) {}
    fn focus(&self, id: u64) {}
    /// The keyboard went to another program (the Start menu, Alt+Tab, Win+Shift+S...). Keys and buttons
    /// still held go up there, so macOS never sees them released.
    fn focus_lost(&self) {}
    fn moved(&self, id: u64, x: i32, y: i32) {}
    /// Windows gave the window a size itself (Snap, Maximize, the window menu).
    fn resized(&self, id: u64, w: i32, h: i32) {}
    /// The user drags an edge (WMSZ_*), by this much since the press; `done` when it is let go. Only the Mac
    /// window follows: the Windows window takes the size that one gets.
    fn resizing(&self, id: u64, edge: u32, by: (i32, i32), done: bool) {}
    fn fullscreen(&self, id: u64, on: bool) {}
    fn minimized(&self, id: u64, on: bool) {}
    /// What a point is to Windows: HTCAPTION for empty title bar (a native drag), HTMINBUTTON for macOS's
    /// yellow button..., HTCLIENT for macOS's own business.
    fn hit_test(&self, id: u64, x: i32, y: i32) -> i32 { HTCLIENT as i32 }
    fn files_dropped(&self, id: u64, files: Vec<PathBuf>) {}
}
impl Events for () {}

/// Where a frame is drawn in a window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct View { x: f32, y: f32, w: f32, h: f32 }

impl View {
    /// The largest that fits, centred.
    fn fitted(client: (i32, i32), source: (i32, i32)) -> View {
        if client.0 <= 0 || client.1 <= 0 || source.0 <= 0 || source.1 <= 0 { return View::default(); }
        let (cw, ch, sw, sh) = (client.0 as f32, client.1 as f32, source.0 as f32, source.1 as f32);
        let scale = (cw / sw).min(ch / sh);
        View { x: (cw - sw * scale) / 2.0, y: (ch - sh * scale) / 2.0, w: sw * scale, h: sh * scale }
    }

    /// A window's point in the source, and whether it is on the picture.
    fn point(self, source: (i32, i32), x: i32, y: i32) -> (i32, i32, bool) {
        if self.w <= 0.0 || self.h <= 0.0 || source.0 <= 0 || source.1 <= 0 { return (x, y, false); }
        let (fx, fy) = (x as f32 - self.x, y as f32 - self.y);
        let inside = fx >= 0.0 && fy >= 0.0 && fx < self.w && fy < self.h;
        ((((fx * source.0 as f32) / self.w).floor() as i32).clamp(0, source.0 - 1),
         (((fy * source.1 as f32) / self.h).floor() as i32).clamp(0, source.1 - 1), inside)
    }
}

struct Window {
    id: u64,
    pid: u32,
    kind: Kind,
    title: String,
    /// In points of the runtime.
    bounds: Rect,
    hwnd: HWND,
    frames: u64,
    /// The user is dragging it (Windows' own loop).
    moving: bool,
    /// The edge (WMSZ_*) the user drags, and where on the screen the press was.
    sizing: Option<(u32, POINT)>,
    fullscreen: bool,
    /// It is being given the runtime's own geometry: not a size of Windows'.
    applying: bool,
    eat_escape: bool,
    restored: RECT,
    restored_style: isize,
    chain: Option<IDXGISwapChain1>,
    target: Option<IDCompositionTarget>,
    root: Option<IDCompositionVisual>,
    visual: Option<IDCompositionVisual>,
    background: Option<(IDCompositionVisual, IDCompositionSurface)>,
    /// The last frame's size, (0, 0) before the first.
    surface: (u32, u32),
}

impl Window {
    /// Where the frame is drawn. Fullscreen and the desktop: fitted. Otherwise at its own size times the
    /// UI scale, never stretched: parts of a window outside the runtime's screen have no pixels and stay empty.
    fn view(&self, client: (i32, i32), scale: f32, density: f32) -> View {
        let b = self.bounds;
        let (sw, sh) = (self.surface.0 as i32, self.surface.1 as i32);
        let has_frame = sw > 0 && sh > 0;
        if self.kind == Kind::Desktop || self.fullscreen { return View::fitted(client, if has_frame { (sw, sh) } else { (b.w, b.h) }); }
        let (cw, ch) = (client.0 as f32, client.1 as f32);
        if b.w <= 0 || b.h <= 0 { return View { x: 0.0, y: 0.0, w: cw, h: ch }; }
        let mut v = View { x: 0.0, y: 0.0, w: b.w as f32 * scale, h: b.h as f32 * scale };
        if has_frame {
            v.w = v.w.min(sw as f32 / density * scale);
            v.h = v.h.min(sh as f32 / density * scale);
        }
        v
    }

    /// What `view` shows, in points.
    fn source(&self, view: View, scale: f32, density: f32) -> (i32, i32) {
        let points = |w: f32, h: f32| ((w.round() as i32).max(1), (h.round() as i32).max(1));
        match self.kind {
            Kind::Desktop if self.surface.0 > 0 => points(self.surface.0 as f32 / density, self.surface.1 as f32 / density),
            Kind::Desktop => (self.bounds.w, self.bounds.h),
            _ if self.fullscreen => (self.bounds.w, self.bounds.h),
            _ => points(view.w / scale, view.h / scale),
        }
    }
}

struct Gpu {
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    factory: IDXGIFactory2,
    composition: IDCompositionDevice,
    adapter: String,
}
// Direct3D is switched to its multithreaded mode below; the others are free-threaded, and all are used under `state`.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    fn new() -> windows::core::Result<Gpu> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
            let (device, context): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), context.unwrap());
            if let Ok(threads) = context.cast::<ID3D11Multithread>() { let _ = threads.SetMultithreadProtected(true); }
            let dxgi: IDXGIDevice = device.cast()?;
            let adapter = dxgi.GetAdapter()?;
            let name = adapter.GetDesc().map(|d| win::from_wide(&d.Description)).unwrap_or_default();
            Ok(Gpu { context, factory: adapter.GetParent()?, composition: DCompositionCreateDevice(&dxgi)?, device, adapter: name })
        }
    }

    /// Makes the window's surface this large. The frame that follows fills it.
    fn resize(&self, w: &mut Window, size: (u32, u32), scale: f32, density: f32) -> windows::core::Result<()> {
        if w.chain.is_some() && w.surface == size { return Ok(()); }
        unsafe {
            if let Some(chain) = &w.chain {
                if chain.ResizeBuffers(2, size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default()).is_ok() {
                    w.surface = size;
                    return self.layout(w, scale, density);
                }
                w.chain = None;
            }
            let chain = self.factory.CreateSwapChainForComposition(&self.device, &DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            }, None)?;
            if w.target.is_none() { w.target = Some(self.composition.CreateTargetForHwnd(com::HWND(w.hwnd), true)?); }
            if w.visual.is_none() {
                let (root, visual) = (self.composition.CreateVisual()?, self.composition.CreateVisual()?);
                // Scaled windows (Settings > Mac app size, fullscreen): bilinear, not blocky pixels.
                visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                root.AddVisual(&visual, true, None)?;
                w.target.as_ref().unwrap().SetRoot(&root)?;
                (w.root, w.visual) = (Some(root), Some(visual));
            }
            w.visual.as_ref().unwrap().SetContent(&chain)?;
            w.chain = Some(chain);
            w.surface = size;
        }
        self.layout(w, scale, density)
    }

    /// Puts the frame in its place in the window, on black where it is fitted.
    fn layout(&self, w: &mut Window, scale: f32, density: f32) -> windows::core::Result<()> {
        let (Some(root), Some(visual)) = (&w.root, &w.visual) else { return Ok(()) };
        if w.surface.0 == 0 || w.surface.1 == 0 { return Ok(()); }
        let client = client_size(w.hwnd);
        let view = w.view(client, scale, density);
        unsafe {
            visual.SetTransform2(&Matrix3x2 { m11: view.w / w.surface.0 as f32, m22: view.h / w.surface.1 as f32, m31: view.x, m32: view.y, ..Default::default() })?;
            let fitted = w.fullscreen || w.kind == Kind::Desktop;
            if fitted && w.background.is_none() {
                let surface = self.composition.CreateSurface(1, 1, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                let mut at = com::POINT::default();
                let texture: ID3D11Texture2D = surface.BeginDraw(None, &mut at)?;
                let (x, y) = (at.x as u32, at.y as u32);
                self.context.UpdateSubresource(&texture, 0, Some(&D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 }),
                    (&raw const BLACK).cast(), 4, 0);
                surface.EndDraw()?;
                let black = self.composition.CreateVisual()?;
                root.AddVisual(&black, false, visual)?;
                w.background = Some((black, surface));
            }
            if let Some((black, surface)) = &w.background {
                black.SetTransform2(&Matrix3x2 { m11: client.0 as f32, m22: client.1 as f32, ..Default::default() })?;
                if fitted { black.SetContent(surface)?; } else { black.SetContent(None)?; }
            }
            self.composition.Commit()
        }
    }

    /// Shows a frame; `dirty` is the part that changed since the last one.
    fn present(&self, w: &mut Window, size: (u32, u32), bgra: &[u8], dirty: Option<Rect>, scale: f32, density: f32) -> windows::core::Result<()> {
        self.resize(w, size, scale, density)?;
        let stride = size.0 * 4;
        let all = Rect { x: 0, y: 0, w: size.0 as i32, h: size.1 as i32 };
        let part = dirty.filter(|d| w.frames > 0 && d.x >= 0 && d.y >= 0 && d.w > 0 && d.h > 0 && d.x + d.w <= all.w && d.y + d.h <= all.h);
        let d = part.unwrap_or(all);
        let chain = w.chain.as_ref().unwrap();
        unsafe {
            let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
            let from = &bgra[d.y as usize * stride as usize + d.x as usize * 4..];
            self.context.UpdateSubresource(&buffer, 0,
                Some(&D3D11_BOX { left: d.x as u32, top: d.y as u32, front: 0, right: (d.x + d.w) as u32, bottom: (d.y + d.h) as u32, back: 1 }),
                from.as_ptr().cast(), stride, 0);
            let mut rect = com::RECT { left: d.x, top: d.y, right: d.x + d.w, bottom: d.y + d.h };
            let what = DXGI_PRESENT_PARAMETERS { DirtyRectsCount: part.is_some() as u32, pDirtyRects: if part.is_some() { &mut rect } else { null_mut() }, ..Default::default() };
            chain.Present1(0, Default::default(), &what).ok()?;
        }
        w.frames += 1;
        Ok(())
    }
}

static BLACK: u32 = 0xff00_0000;

struct State {
    windows: HashMap<u64, Window>,
    /// Points of the runtime to Windows pixels.
    scale: f32,
    /// Frame pixels per point (2 on a HiDPI runtime screen).
    density: f32,
}
// The COM objects in it are free-threaded and used under its lock; a window handle belongs to the process.
unsafe impl Send for State {}

impl State {
    fn at(&self, hwnd: HWND) -> Option<&Window> { self.windows.values().find(|w| w.hwnd == hwnd) }

    /// A window's place on the Windows desktop, in pixels.
    fn display_rect(&self, w: &Window) -> RECT {
        let px = |v: i32| (v as f32 * self.scale).round() as i32;
        let b = w.bounds;
        let parent = self.windows.values().find(|p| w.kind == Kind::Menu && p.fullscreen && p.pid == w.pid && p.bounds.w > 0);
        let Some(p) = parent else {
            let (left, top) = (px(b.x), px(b.y));
            return RECT { left, top, right: left + px(b.w), bottom: top + px(b.h) };
        };
        let (view, screen) = (View::fitted(client_size(p.hwnd), (p.bounds.w, p.bounds.h)), window_rect(p.hwnd));
        let scale = view.w / p.bounds.w as f32;
        let left = screen.left + (view.x + (b.x - p.bounds.x) as f32 * scale) as i32;
        let top = screen.top + (view.y + (b.y - p.bounds.y) as f32 * scale) as i32;
        RECT { left, top, right: left + (b.w as f32 * scale) as i32, bottom: top + (b.h as f32 * scale) as i32 }
    }
}

struct Shown { id: u64, pid: u32, kind: Kind, title: String, bounds: Rect, visible: bool }

/// What other threads ask of the windows' thread.
enum Command {
    Show(Shown),
    Close(u64),
    Scale(f32),
    Fullscreen(u64, bool),
    Restack(Vec<u64>, bool),
    Activate(u64),
    Quit,
}
const COMMAND: u32 = WM_APP + 1;

pub struct Compositor {
    gpu: OnceLock<Gpu>,
    events: OnceLock<Arc<dyn Events>>,
    /// The message-only window that takes the commands; null while not running.
    control: AtomicPtr<core::ffi::c_void>,
    state: Mutex<State>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

const CLASS: &str = "RwsmRootlessWindowClass";

impl Compositor {
    /// Shows nothing until it is started.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Compositor {
        Compositor {
            gpu: OnceLock::new(), events: OnceLock::new(), control: AtomicPtr::new(null_mut()),
            state: Mutex::new(State { windows: HashMap::new(), scale: 1.0, density: 1.0 }), thread: Mutex::new(None),
        }
    }

    /// Takes the graphics card and starts the windows' thread, which also makes this process aware of
    /// each monitor's scale. Once only.
    pub fn start(self: &Arc<Self>, events: Arc<dyn Events>) -> Result<(), String> {
        let gpu = Gpu::new().map_err(|e| format!("the graphics card can't be used: {}", e.message()))?;
        if self.gpu.set(gpu).is_err() || self.events.set(events).is_err() { return Err("the compositor has already run".into()); }
        let (ready, started) = mpsc::channel();
        let me = self.clone();
        *self.thread.lock().unwrap() = Some(std::thread::spawn(move || me.run(ready)));
        started.recv().map_err(|_| "the windows' thread ended".to_string())
    }

    /// Closes every window.
    pub fn stop(&self) {
        self.post(Command::Quit);
        if let Some(thread) = self.thread.lock().unwrap().take() { let _ = thread.join(); }
    }

    pub fn gpu_name(&self) -> &str { self.gpu.get().map_or("", |g| &g.adapter) }

    fn run(&self, ready: mpsc::Sender<()>) {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let (class, module) = (win::wide(CLASS), GetModuleHandleW(null()));
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(window_proc), hInstance: module,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..Default::default()
            });
            let control = CreateWindowExW(0, class.as_ptr(), win::wide("RwsmControl").as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), module, null());
            SetWindowLongPtrW(control, GWLP_USERDATA, self as *const Compositor as isize);
            self.control.store(control, Ordering::Release);
            let _ = ready.send(());

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            self.control.store(null_mut(), Ordering::Release);
            let ids: Vec<u64> = self.state().windows.keys().copied().collect();
            for id in ids { self.close_window(id); }
            DestroyWindow(control);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    fn post(&self, command: Command) -> bool {
        let control = self.control.load(Ordering::Acquire);
        if control.is_null() { return false; }
        let command = Box::into_raw(Box::new(command));
        let sent = unsafe { PostMessageW(control, COMMAND, 0, command as isize) } != 0;
        if !sent { drop(unsafe { Box::from_raw(command) }); }
        sent
    }

    /// Opens a window, or gives the one with this id a new place, title or visibility.
    pub fn show(&self, id: u64, pid: u32, kind: Kind, title: &str, bounds: Rect, visible: bool) -> bool {
        self.post(Command::Show(Shown { id, pid, kind, title: title.into(), bounds, visible }))
    }

    pub fn close(&self, id: u64) -> bool { self.post(Command::Close(id)) }

    /// The size of Mac windows on Windows: 1 to 3 pixels per point. Without it a 150 % or 200 % display
    /// showed Mac apps with text far smaller than every Windows app.
    pub fn set_scale(&self, scale: f32) {
        let scale = scale.clamp(1.0, 3.0);
        if !self.post(Command::Scale(scale)) { self.state().scale = scale; }
    }
    pub fn scale(&self) -> f32 { self.state().scale }

    pub fn set_density(&self, pixels_per_point: f32) {
        if (0.25..8.0).contains(&pixels_per_point) { self.state().density = pixels_per_point; }
    }

    /// Puts an app's window into fullscreen or takes it out, as its green button does.
    pub fn set_fullscreen(&self, id: u64, on: bool) { self.post(Command::Fullscreen(id, on)); }

    /// Stacks these app windows (the lowest first) as macOS does, without moving them in front of other
    /// programs' windows. With `activate`, and one of RWSM's in the foreground, the last one takes the
    /// focus. Nothing changes when the last one's app is in front already.
    pub fn restack(&self, order: Vec<u64>, activate: bool) { if !order.is_empty() { self.post(Command::Restack(order, activate)); } }

    /// Brings the window to the front with the focus, out of the taskbar when it is minimized.
    pub fn activate(&self, id: u64) { self.post(Command::Activate(id)); }

    /// Shows a frame of BGRA pixels (premultiplied) in a window; `dirty` is the part that changed.
    pub fn present(&self, id: u64, width: u32, height: u32, bgra: &[u8], dirty: Option<Rect>) -> bool {
        if width == 0 || height == 0 || bgra.len() < width as usize * height as usize * 4 { return false; }
        let Some(gpu) = self.gpu.get() else { return false };
        let framed = {
            let state = &mut *self.state();
            let Some(w) = state.windows.get_mut(&id) else { return false };
            if gpu.present(w, (width, height), bgra, dirty, state.scale, state.density).is_err() { return false; }
            // Not before there is something in it: an empty frame would show.
            (w.frames == 1 && matches!(w.kind, Kind::App | Kind::Menu) && !w.fullscreen).then_some(w.hwnd)
        };
        if let Some(hwnd) = framed { frame(hwnd, true); }
        true
    }

    /// The window's place on the Windows desktop as it is now, in pixels; None when it can't be seen.
    pub fn screen_rect(&self, id: u64) -> Option<RECT> {
        let hwnd = self.state().windows.get(&id)?.hwnd;
        unsafe { (IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0).then(|| window_rect(hwnd)) }
    }

    /// Gives the window its app's icon and place in the taskbar. False while it isn't open yet.
    pub fn identify(&self, id: u64, app: &str, name: &str) -> bool {
        let Some(hwnd) = self.state().windows.get(&id).map(|w| w.hwnd as usize) else { return false };
        shell::identify_window(hwnd as HWND, app, name);
        true
    }

    pub fn list(&self) -> Vec<Value> {
        self.state().windows.values().map(|w| json!({
            "id": w.id, "pid": w.pid, "title": w.title, "width": w.bounds.w, "height": w.bounds.h, "frames": w.frames,
        })).collect()
    }

    // The rest runs on the windows' thread.

    fn events(&self) -> &dyn Events { &**self.events.get().unwrap() }

    fn command(&self, command: Command) {
        match command {
            Command::Show(s) if self.state().windows.contains_key(&s.id) => self.update_window(s),
            Command::Show(s) => self.open_window(s),
            Command::Close(id) => self.close_window(id),
            Command::Scale(scale) => self.rescale(scale),
            Command::Fullscreen(id, on) => {
                let differs = self.state().windows.get(&id).is_some_and(|w| w.fullscreen != on);
                if differs { self.toggle_fullscreen(id); }
            }
            Command::Restack(order, activate) => self.restack_windows(&order, activate),
            Command::Activate(id) => {
                let hwnd = self.state().windows.get(&id).map(|w| w.hwnd);
                if let Some(hwnd) = hwnd { unsafe { if IsIconic(hwnd) != 0 { ShowWindow(hwnd, SW_RESTORE); } SetForegroundWindow(hwnd); } }
            }
            Command::Quit => unsafe { PostQuitMessage(0) },
        }
    }

    fn layout(&self, id: u64) {
        let state = &mut *self.state();
        if let (Some(gpu), Some(w)) = (self.gpu.get(), state.windows.get_mut(&id)) { let _ = gpu.layout(w, state.scale, state.density); }
    }

    fn open_window(&self, s: Shown) {
        let (style, ex_style) = match s.kind {
            Kind::App => (WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX, WS_EX_APPWINDOW),
            Kind::Menu => (WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE),
            Kind::Plain | Kind::Desktop => (WS_OVERLAPPEDWINDOW, 0),
        };
        let title = if s.title.is_empty() { "macOS Application (RWSM)" } else { &s.title };
        let mut window = Window {
            id: s.id, pid: s.pid, kind: s.kind, title: s.title.clone(), bounds: s.bounds, hwnd: null_mut(), frames: 0, moving: false, sizing: None,
            fullscreen: false, applying: true, eat_escape: false, restored: RECT::default(), restored_style: 0,
            chain: None, target: None, root: None, visual: None, background: None, surface: (0, 0),
        };
        let at = self.state().display_rect(&window);
        let width = if at.right > at.left { at.right - at.left } else { 800 };
        let height = if at.bottom > at.top { at.bottom - at.top } else { 600 };
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | ex_style, win::wide(CLASS).as_ptr(), win::wide(title).as_ptr(), style,
                at.left, at.top, width, height, null_mut(), null_mut(), GetModuleHandleW(null()), null());
            if hwnd.is_null() { return; }
            // No Windows input method here: Pinyin and the others keep every key to compose their own
            // text, which has nowhere to go. The keys go to macOS as they are, and its own does the composing.
            ImmAssociateContext(hwnd, null_mut());
            if style & WS_POPUP != 0 { frame(hwnd, false); }
            DragAcceptFiles(hwnd, 1);
            window.hwnd = hwnd;
            {
                let state = &mut *self.state();
                if let Some(gpu) = self.gpu.get() { let _ = gpu.resize(&mut window, (width as u32, height as u32), state.scale, state.density); }
                state.windows.insert(s.id, window);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, self as *const Compositor as isize);
            if s.visible {
                ShowWindow(hwnd, if s.kind == Kind::Menu { SW_SHOWNOACTIVATE } else { SW_SHOW });
                if s.kind != Kind::Menu { SetForegroundWindow(hwnd); }
            }
        }
        if let Some(w) = self.state().windows.get_mut(&s.id) { w.applying = false; }
    }

    /// The window list arrives about ten times a second, mostly unchanged: the window is touched only
    /// for real changes, and never moved while the user is dragging it.
    fn update_window(&self, s: Shown) {
        let (hwnd, renamed, to) = {
            let state = &mut *self.state();
            let Some(w) = state.windows.get_mut(&s.id) else { return };
            let renamed = w.title != s.title;
            (w.title, w.bounds) = (s.title.clone(), s.bounds);
            // The user sizes and places the desktop's window; the runtime never moves it.
            let ours = !w.moving && !w.fullscreen && w.kind != Kind::Desktop;
            let (w, hwnd) = (&state.windows[&s.id], state.windows[&s.id].hwnd);
            let (at, to) = (window_rect(hwnd), state.display_rect(w));
            let moves = ours && (at.left, at.top, at.right, at.bottom) != (to.left, to.top, to.right, to.bottom);
            state.windows.get_mut(&s.id).unwrap().applying = moves;
            (hwnd, renamed, moves.then_some(to))
        };
        unsafe {
            if renamed { SetWindowTextW(hwnd, win::wide(&s.title).as_ptr()); }
            if let Some(to) = to {
                SetWindowPos(hwnd, null_mut(), to.left, to.top, to.right - to.left, to.bottom - to.top,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING);
                if let Some(w) = self.state().windows.get_mut(&s.id) { w.applying = false; }
            }
            self.layout(s.id);
            if !s.visible { ShowWindow(hwnd, SW_HIDE); }
            else if IsWindowVisible(hwnd) == 0 { ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
        }
    }

    fn close_window(&self, id: u64) {
        let window = self.state().windows.remove(&id);
        if let Some(w) = window { unsafe { DestroyWindow(w.hwnd); } }
    }

    /// Geometry only arrives when a window changes in the runtime: the open windows take the new scale now.
    fn rescale(&self, scale: f32) {
        let windows: Vec<(u64, HWND, Option<RECT>)> = {
            let mut state = self.state();
            if state.scale == scale { return; }
            state.scale = scale;
            state.windows.values().map(|w| {
                let ours = !w.moving && !w.fullscreen && w.kind != Kind::Desktop;
                (w.id, w.hwnd, ours.then(|| state.display_rect(w)))
            }).collect()
        };
        for (id, hwnd, to) in windows {
            if let Some(to) = to { place(hwnd, to, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER); }
            self.layout(id);
        }
    }

    /// The streamer makes the Mac window fill its screen meanwhile and puts it back afterwards:
    /// only then is the picture sharp and the right shape.
    fn toggle_fullscreen(&self, id: u64) {
        let (hwnd, pid, on, style, to) = {
            let state = &mut *self.state();
            let Some(w) = state.windows.get_mut(&id).filter(|w| w.kind != Kind::Menu) else { return };
            let (hwnd, pid) = (w.hwnd, w.pid);
            if w.fullscreen {
                w.fullscreen = false;
                let w = &state.windows[&id];
                // The desktop goes back to the size the user gave its window, an app to the one it has now.
                let size = if w.kind == Kind::Desktop { w.restored } else { state.display_rect(w) };
                let (left, top) = (w.restored.left, w.restored.top);
                (hwnd, pid, false, w.restored_style, RECT { left, top, right: left + size.right - size.left, bottom: top + size.bottom - size.top })
            } else {
                let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                unsafe {
                    if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) == 0 { return; }
                    (w.restored, w.restored_style) = (window_rect(hwnd), GetWindowLongPtrW(hwnd, GWL_STYLE));
                }
                w.fullscreen = true;
                let bare = w.restored_style as u32 & !(WS_CAPTION | WS_THICKFRAME | WS_BORDER) | WS_POPUP;
                (hwnd, pid, true, bare as isize, monitor.rcMonitor)
            }
        };
        unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, style); }
        if style as u32 & WS_CAPTION != WS_CAPTION { frame(hwnd, !on); }
        place(hwnd, to, SWP_FRAMECHANGED | SWP_NOOWNERZORDER | if on { 0 } else { SWP_NOZORDER });
        self.layout(id);
        unsafe { SetForegroundWindow(hwnd); }
        let menus: Vec<(u64, HWND, RECT)> = {
            let state = self.state();
            state.windows.values().filter(|w| w.kind == Kind::Menu && w.pid == pid).map(|w| (w.id, w.hwnd, state.display_rect(w))).collect()
        };
        for (menu, hwnd, to) in menus {
            place(hwnd, to, SWP_NOZORDER | SWP_NOACTIVATE);
            self.layout(menu);
        }
        self.events().fullscreen(id, on);
    }

    fn restack_windows(&self, order: &[u64], activate: bool) {
        // The one in front in macOS is minimized here: no other window takes its place.
        let front = order.last().and_then(|id| self.state().windows.get(id).map(|w| w.hwnd));
        if front.is_some_and(|hwnd| unsafe { IsIconic(hwnd) != 0 }) { return; }
        // (window, pid, whether the user is dragging it)
        let ours: HashMap<u64, (HWND, u32, bool)> = self.state().windows.values().filter(|w| w.kind != Kind::Menu && !w.fullscreen)
            .filter(|w| unsafe { IsWindowVisible(w.hwnd) != 0 && IsIconic(w.hwnd) == 0 })
            .map(|w| (w.id, (w.hwnd, w.pid, w.moving))).collect();
        let pid_of = |h: HWND| ours.values().find(|w| w.0 == h).map(|w| w.1);
        let top_of_ours = || unsafe {
            let mut h = GetTopWindow(null_mut());
            while !h.is_null() && pid_of(h).is_none() { h = GetWindow(h, GW_HWNDNEXT); }
            (!h.is_null()).then_some(h)
        };
        // Within one app Windows' own order stands (the window the user picked there).
        let front = order.last().and_then(|id| self.state().windows.get(id).map(|w| w.pid));
        if front.is_some() && top_of_ours().and_then(pid_of) == front { return; }
        let mut last = null_mut();
        for &(window, ..) in order.iter().filter_map(|id| ours.get(id)).filter(|w| !w.2) {
            last = window;
            let Some(top) = top_of_ours().filter(|&top| top != window) else { continue };
            unsafe {
                // Right above RWSM's top window: below whatever other window is above that one.
                let mut after = GetWindow(top, GW_HWNDPREV);
                if after.is_null() || GetWindowLongPtrW(after, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0 { after = HWND_TOP; }
                SetWindowPos(window, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
        }
        unsafe {
            let foreground = GetForegroundWindow();
            if activate && !last.is_null() && foreground != last && pid_of(foreground).is_some() { SetForegroundWindow(last); }
        }
    }

    /// A point of the window's client area in the runtime's points, and whether it is on the picture.
    fn point(&self, id: u64, x: i32, y: i32) -> (i32, i32, bool) {
        let state = self.state();
        let Some(w) = state.windows.get(&id) else { return (x, y, false) };
        let view = w.view(client_size(w.hwnd), state.scale, state.density);
        view.point(w.source(view, state.scale, state.density), x, y)
    }

    fn screen_point(&self, id: u64, hwnd: HWND, l: LPARAM) -> (i32, i32, bool) {
        let p = to_client(hwnd, l);
        self.point(id, p.x, p.y)
    }

    fn hit_test(&self, id: u64, hwnd: HWND, l: LPARAM) -> i32 {
        let p = to_client(hwnd, l);
        let (kind, fullscreen, scale) = {
            let state = self.state();
            let Some(w) = state.windows.get(&id) else { return HTCLIENT as i32 };
            (w.kind, w.fullscreen, state.scale)
        };
        if kind == Kind::App && !fullscreen {
            if let Some(edge) = edge_at(p.x, p.y, client_size(hwnd), scale) { return edge as i32; }
        }
        let (x, y, inside) = self.point(id, p.x, p.y);
        if !inside { return HTCLIENT as i32; }
        let hit = self.events().hit_test(id, x, y);
        if kind == Kind::Menu || fullscreen && hit == HTCAPTION as i32 { HTCLIENT as i32 } else { hit }
    }

    /// Handles a message for one of the windows. None: Windows' own way.
    fn message(&self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let (id, kind, fullscreen, applying, sizing, scale) = {
            let state = self.state();
            let window = state.at(hwnd)?;
            (window.id, window.kind, window.fullscreen, window.applying, window.sizing, state.scale)
        };
        let points = |v: i32| (v as f32 / scale).round() as i32;
        let pulled = |from: POINT| { let at = cursor(); (points(at.x - from.x), points(at.y - from.y)) };
        // The desktop's window has a real Windows title bar; its buttons, dragging, double-click and menu
        // are Windows' own. The handling below is for apps, whose title bar macOS draws.
        if kind == Kind::Desktop && matches!(msg, WM_NCLBUTTONDOWN..=WM_NCMBUTTONDBLCLK) { return None; }
        match msg {
            WM_DROPFILES => {
                let files = dropped_files(w as _);
                if !files.is_empty() { self.events().files_dropped(id, files); }
            }
            WM_CLOSE => self.events().close(id),
            WM_SETFOCUS => { self.events().focus(id); return None; }
            WM_KILLFOCUS => {
                // Going to another Mac app's window keeps the keys held.
                let ours = self.state().at(w as HWND).is_some();
                if !ours { self.events().focus_lost(); }
                return None;
            }
            WM_NCHITTEST if matches!(kind, Kind::App | Kind::Menu) => return Some(self.hit_test(id, hwnd, l) as LRESULT),
            WM_SETCURSOR => {
                // Without a sizing frame Windows shows the arrow on the edges too.
                let shape = match low(l) as u32 {
                    HTLEFT | HTRIGHT => IDC_SIZEWE,
                    HTTOP | HTBOTTOM => IDC_SIZENS,
                    HTTOPLEFT | HTBOTTOMRIGHT => IDC_SIZENWSE,
                    HTTOPRIGHT | HTBOTTOMLEFT => IDC_SIZENESW,
                    // macOS draws its own pointer in the picture. Beside it (Mac mode's black bars, its Windows title bar) the arrow stays.
                    _ => {
                        let mut at = cursor();
                        unsafe { ScreenToClient(hwnd, &mut at); }
                        if !self.point(id, at.x, at.y).2 { return None; }
                        unsafe { SetCursor(null_mut()); }
                        return Some(1);
                    }
                };
                unsafe { SetCursor(LoadCursorW(null_mut(), shape)); }
                return Some(1);
            }
            // macOS's pointer has to follow over its title bar and buttons too.
            WM_NCMOUSEMOVE => {
                let (x, y, inside) = self.screen_point(id, hwnd, l);
                if inside && !(HTLEFT..=HTBOTTOMRIGHT).contains(&(w as u32)) { self.events().mouse_move(id, x, y); }
                return None;
            }
            WM_NCLBUTTONDOWN => match w as u32 {
                HTMINBUTTON => unsafe { ShowWindow(hwnd, SW_MINIMIZE); },
                HTMAXBUTTON => self.toggle_fullscreen(id),
                HTCLOSE => {}
                // Not Windows' size loop: that sizes this window at once, whether the app follows or not.
                edge @ HTLEFT..=HTBOTTOMRIGHT => {
                    self.state().windows.get_mut(&id)?.sizing = Some((edge - 9 /* WMSZ_* */, cursor()));
                    unsafe { SetCapture(hwnd); }
                }
                HTCAPTION => {
                    // On a title bar Windows leaves this to its own handling of the press, which a click never reaches.
                    unsafe { SetForegroundWindow(hwnd); }
                    // Drag or click? Sending the press to macOS first made it drag the window inside its own
                    // screen while Windows moved this one.
                    let at = POINT { x: low(l), y: high(l) };
                    // GetAsyncKeyState reads the physical button; the primary one is the right one when swapped.
                    let primary = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
                    if unsafe { DragDetect(hwnd, at) != 0 && GetAsyncKeyState(primary as i32) < 0 } { return None; }   // still held: move the window
                    self.click(id, hwnd, l);
                }
                _ => return None,
            },
            WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_NCRBUTTONDBLCLK | WM_NCMBUTTONDOWN | WM_NCMBUTTONUP | WM_NCMBUTTONDBLCLK => {
                let (x, y, inside) = self.screen_point(id, hwnd, l);
                let button = if msg <= WM_NCRBUTTONDBLCLK { 1 } else { 2 };
                if inside { self.events().button(id, button, x, y, msg != WM_NCRBUTTONUP && msg != WM_NCMBUTTONUP); }
            }
            WM_NCLBUTTONUP if matches!(w as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {}
            // No Windows maximize (the Mac app owns its size): the second click of a double-click goes to the app.
            WM_NCLBUTTONDBLCLK => if w as u32 == HTCAPTION { self.click(id, hwnd, l); },
            WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
                // Meanwhile Windows owns the position: moving the window back under the mouse made drags stutter.
                self.state().windows.get_mut(&id)?.moving = msg == WM_ENTERSIZEMOVE;
                return None;
            }
            WM_CAPTURECHANGED => {   // also after ReleaseCapture
                let (edge, from) = self.state().windows.get_mut(&id)?.sizing.take()?;
                self.events().resizing(id, edge, pulled(from), true);
            }
            WM_MOVE => {
                // Only the user's own moves: by the time the runtime's come back here it may be a step further,
                // and the window would stay beside its place. A minimized one is far off the screen.
                if fullscreen || applying || unsafe { IsIconic(hwnd) } != 0 { return Some(0); }
                self.events().moved(id, points(low(l)), points(high(l)));
                return None;
            }
            WM_SIZE => {
                self.layout(id);
                self.events().minimized(id, w as u32 == SIZE_MINIMIZED);
                // Sizes Windows chose itself (Snap, Maximize, the window menu, Win+arrows) go to the runtime.
                let chosen = self.state().windows.get(&id).is_some_and(|w| !w.applying && !w.moving && !w.fullscreen && w.kind != Kind::Menu);
                if chosen && w as u32 != SIZE_MINIMIZED { self.events().resized(id, points(l as u16 as i32), points((l >> 16) as u16 as i32)); }
                return None;
            }
            WM_MOUSEMOVE if sizing.is_some() => { let (edge, from) = sizing?; self.events().resizing(id, edge, pulled(from), false); }
            WM_LBUTTONDOWN..=WM_MBUTTONDBLCLK if sizing.is_some() => if msg == WM_LBUTTONUP { unsafe { ReleaseCapture(); } },
            WM_MOUSEMOVE => {
                let (x, y, inside) = self.point(id, low(l), high(l));
                // A held button sends no WM_SETCURSOR, and a drag can leave the picture, where macOS has no pointer.
                if w as u32 & (MK_LBUTTON | MK_RBUTTON | MK_MBUTTON) != 0 {
                    unsafe { SetCursor(if inside { null_mut() } else { LoadCursorW(null_mut(), IDC_ARROW) }); }
                }
                self.events().mouse_move(id, x, y);
            }
            WM_LBUTTONDOWN..=WM_MBUTTONDBLCLK => {
                let down = !matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP);
                // Moves keep coming while a button is held (drags that leave the window).
                unsafe {
                    if down { SetCapture(hwnd); } else if w as u32 & (MK_LBUTTON | MK_RBUTTON | MK_MBUTTON) == 0 { ReleaseCapture(); }
                }
                let (x, y, inside) = self.point(id, low(l), high(l));
                if inside || !down { self.events().button(id, (msg - WM_LBUTTONDOWN) / 3, x, y, down); }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {   // the second: a touchpad's sideways swipe, a tilting wheel
                let (x, y, inside) = self.screen_point(id, hwnd, l);
                let notches = (w >> 16) as i16 as f32 / WHEEL_DELTA as f32;
                let (sideways, up) = if msg == WM_MOUSEHWHEEL { (notches, 0.0) } else { (0.0, notches) };
                if inside { self.events().scroll(id, x, y, sideways, up); }
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => self.key(id, kind, hwnd, msg, w, l),
            _ => return None,
        }
        Some(0)
    }

    /// A click on the title bar that turned out not to be a drag.
    fn click(&self, id: u64, hwnd: HWND, l: LPARAM) {
        let (x, y, _) = self.screen_point(id, hwnd, l);
        self.events().button(id, 0, x, y, true);
        self.events().button(id, 0, x, y, false);
    }

    fn key(&self, id: u64, kind: Kind, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) {
        let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let (extended, repeat, alt) = (l >> 24 & 1 != 0, down && l >> 30 & 1 != 0, l >> 29 & 1 != 0);
        let mut vk = w as u16;
        if vk == VK_PROCESSKEY {
            // A key an input method took anyway: which one it was is in the scan code.
            let scan = (l >> 16 & 0xff) as u32 | if extended { 0xe000 } else { 0 };
            vk = match unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } as u16 {
                0 => return,
                VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
                VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
                VK_LMENU | VK_RMENU => VK_MENU,
                other => other,
            };
        }
        // AltGr (Croatian, German... layouts: @ [ ] { } \ | €) arrives as a made-up left Ctrl and at once the
        // right Alt, at the same time. Ctrl is Command in macOS, so AltGr+V became a shortcut and nothing was
        // typed. Without that Ctrl macOS gets Option, its own AltGr.
        if vk == VK_CONTROL && !extended {
            let mut next = MSG::default();
            let pair = match msg { WM_KEYDOWN => WM_SYSKEYDOWN, WM_KEYUP => WM_SYSKEYUP, other => other };
            unsafe {
                if PeekMessageW(&mut next, hwnd, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE) != 0 && (next.message == msg || next.message == pair)
                    && next.wParam == VK_MENU as usize && next.lParam >> 24 & 1 != 0 && next.time == GetMessageTime() as u32 { return; }
            }
        }
        if vk == VK_F11 || vk == VK_RETURN && alt {
            if down && !repeat { self.toggle_fullscreen(id); }
            return;
        }
        // Escape leaves an app's fullscreen, and macOS gets neither its press nor its release. The desktop's
        // Escape is macOS's: F11 and Alt+Enter leave its fullscreen.
        if vk == VK_ESCAPE && kind != Kind::Desktop {
            let (leave, eaten) = {
                let mut state = self.state();
                let Some(window) = state.windows.get_mut(&id) else { return };
                let (leave, eaten) = (window.fullscreen && down, window.fullscreen || window.eat_escape);
                window.eat_escape = down && (leave || window.eat_escape);
                (leave, eaten)
            };
            if leave { self.toggle_fullscreen(id); }
            if eaten { return; }
        }
        self.events().key(id, vk as u32, down, repeat);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        // Set by the thread that owns the compositor and the windows, for as long as they exist.
        let Some(me) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Compositor).as_ref() else { return DefWindowProcW(hwnd, msg, w, l) };
        if msg == COMMAND && hwnd == me.control.load(Ordering::Acquire) {
            me.command(*Box::from_raw(l as *mut Command));
            return 0;
        }
        me.message(hwnd, msg, w, l).unwrap_or_else(|| DefWindowProcW(hwnd, msg, w, l))
    }
}

// Signed: a monitor left of or above the main one has negative coordinates.
fn low(l: LPARAM) -> i32 { l as i16 as i32 }
fn high(l: LPARAM) -> i32 { (l >> 16) as i16 as i32 }

fn to_client(hwnd: HWND, l: LPARAM) -> POINT {
    let mut p = POINT { x: low(l), y: high(l) };
    unsafe { ScreenToClient(hwnd, &mut p); }
    p
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p); }
    p
}

/// Gives a window without a title bar Windows' own outline, shadow and (Windows 11) round corners, or takes them away.
fn frame(hwnd: HWND, on: bool) {
    let (corners, border) = if on { (2u32 /* round */, 0xFFFF_FFFFu32 /* the theme's */) } else { (1 /* don't round */, 0xFFFF_FFFE /* none */) };
    unsafe {
        for (attribute, value) in [(2 /* non-client rendering */, 2 /* on */), (33 /* corner preference */, corners), (34 /* border colour */, border)] {
            DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4);
        }
        // Windows 10 has a shadow only for windows with some frame. The picture covers this one.
        let edge = on as i32;
        DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: edge, cxRightWidth: edge, cyTopHeight: edge, cyBottomHeight: edge });
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r); }
    (r.right, r.bottom)
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r); }
    r
}

fn place(hwnd: HWND, to: RECT, flags: SET_WINDOW_POS_FLAGS) {
    unsafe { SetWindowPos(hwnd, null_mut(), to.left, to.top, to.right - to.left, to.bottom - to.top, flags); }
}

/// The edge or corner to size a window by at this point. The corners reach further in, diagonally, so
/// macOS's round ones can be grabbed on the border that is seen, clear of the traffic lights.
fn edge_at(x: i32, y: i32, (w, h): (i32, i32), scale: f32) -> Option<u32> {
    let band = ((4.0 * scale).round() as i32).max(5);
    let corner = ((12.0 * scale).round() as i32).max(12);
    let (left, right, top, bottom) = (x, w - 1 - x, y, h - 1 - y);
    let near = |a: i32, b: i32| a < corner && b < corner && a + b < corner + band;
    [(near(left, top), HTTOPLEFT), (near(right, top), HTTOPRIGHT), (near(left, bottom), HTBOTTOMLEFT), (near(right, bottom), HTBOTTOMRIGHT),
     (top < band, HTTOP), (bottom < band, HTBOTTOM), (left < band, HTLEFT), (right < band, HTRIGHT)]
        .into_iter().find(|(hit, _)| *hit).map(|(_, edge)| edge)
}

fn dropped_files(drop: *mut core::ffi::c_void) -> Vec<PathBuf> {
    unsafe {
        let files = (0..DragQueryFileW(drop, u32::MAX, null_mut(), 0).min(64)).filter_map(|i| {
            let mut path = vec![0; DragQueryFileW(drop, i, null_mut(), 0) as usize + 1];
            let length = DragQueryFileW(drop, i, path.as_mut_ptr(), path.len() as u32) as usize;
            (length > 0).then(|| OsString::from_wide(&path[..length]).into())
        }).collect();
        DragFinish(drop);
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn fits_a_picture_and_finds_its_points() {
        let view = View::fitted((1920, 1080), (800, 600));
        assert_eq!(view, View { x: 240.0, y: 0.0, w: 1440.0, h: 1080.0 });
        assert_eq!(view.point((800, 600), 960, 540), (400, 300, true));
        assert!(!view.point((800, 600), 10, 540).2);
        assert_eq!(View::fitted((0, 1080), (800, 600)), View::default());
    }

    #[test]
    fn finds_the_edges() {
        let edge = |x, y| edge_at(x, y, (800, 600), 1.0);
        assert_eq!((edge(0, 0), edge(799, 0), edge(0, 599), edge(799, 599)), (Some(HTTOPLEFT), Some(HTTOPRIGHT), Some(HTBOTTOMLEFT), Some(HTBOTTOMRIGHT)));
        assert_eq!((edge(400, 2), edge(400, 597), edge(2, 300), edge(797, 300)), (Some(HTTOP), Some(HTBOTTOM), Some(HTLEFT), Some(HTRIGHT)));
        assert_eq!((edge(11, 11), edge(400, 300)), (None, None));
    }

    #[derive(Default)]
    struct Seen { pointer: Mutex<(i32, i32)>, presses: Mutex<Vec<u32>>, fullscreen: Mutex<Vec<bool>>, pulls: Mutex<Vec<(u32, (i32, i32), bool)>> }
    impl Events for Seen {
        fn mouse_move(&self, _: u64, x: i32, y: i32) { *self.pointer.lock().unwrap() = (x, y); }
        fn button(&self, _: u64, button: u32, _: i32, _: i32, down: bool) { if down { self.presses.lock().unwrap().push(button); } }
        fn fullscreen(&self, _: u64, on: bool) { self.fullscreen.lock().unwrap().push(on); }
        fn resizing(&self, _: u64, edge: u32, by: (i32, i32), done: bool) { self.pulls.lock().unwrap().push((edge, by, done)); }
    }

    /// Shows real windows for a moment, in front of the others: run it by itself, with a graphics card.
    #[test]
    #[ignore]
    fn a_window_goes_fullscreen_and_back() {
        let (seen, compositor) = (Arc::new(Seen::default()), Arc::new(Compositor::new()));
        assert!(!compositor.show(77, 7, Kind::App, "", Rect::default(), true));
        compositor.start(seen.clone()).unwrap();
        let title = format!("RWSM fullscreen test {}", std::process::id());
        let mut at = Rect { x: 80, y: 70, w: 800, h: 600 };
        assert!(compositor.show(77, 7, Kind::App, &title, at, true));
        let find = |title: &str| (0..100).find_map(|_| {
            sleep(Duration::from_millis(10));
            let h = unsafe { FindWindowW(win::wide(CLASS).as_ptr(), win::wide(title).as_ptr()) };
            (!h.is_null()).then_some(h)
        }).unwrap();
        let hwnd = find(&title);
        let send = |msg: u32, w: u32, l: isize| unsafe { SendMessageW(hwnd, msg, w as usize, l) };
        let at_point = |x: i32, y: i32| (y << 16 | x & 0xffff) as isize;
        let rect = |h| { let r = window_rect(h); (r.left, r.top, r.right, r.bottom) };
        let pixels = vec![200u8; 800 * 600 * 4];
        assert!((0..50).any(|_| { sleep(Duration::from_millis(10)); compositor.present(77, 800, 600, &pixels, None) }));
        assert!(compositor.present(77, 800, 600, &pixels, Some(Rect { x: 0, y: 10, w: 800, h: 5 })));
        assert!(!compositor.present(77, 800, 600, &pixels[4..], None) && !compositor.present(1, 800, 600, &pixels, None));
        let original = rect(hwnd);
        assert_eq!(original, (80, 70, 880, 670));
        // Over the picture macOS's own pointer is the only one, and it follows over the title bar too.
        let hidden = || (0..100).any(|_| {
            sleep(Duration::from_millis(10));
            let mut now = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            unsafe { GetCursorInfo(&mut now) != 0 && now.hCursor.is_null() }
        });
        unsafe { SetCursorPos(479, 370); SetCursorPos(480, 370); }
        assert!(hidden());
        send(WM_NCMOUSEMOVE, HTCAPTION, at_point(280, 85));
        assert_eq!(*seen.pointer.lock().unwrap(), (200, 15));

        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor); }
        let m = monitor.rcMonitor;
        let full = (m.left, m.top, m.right, m.bottom);
        send(WM_KEYDOWN, VK_F11 as u32, 0);
        assert_eq!(rect(hwnd), full);
        send(WM_KEYUP, VK_F11 as u32, 0);
        assert!(compositor.present(77, 800, 600, &pixels, None));
        let (w, h) = (m.right - m.left, m.bottom - m.top);
        send(WM_MOUSEMOVE, 0, at_point(w / 2, h / 2));
        let (x, y) = *seen.pointer.lock().unwrap();
        assert!((x - 400).abs() <= 1 && (y - 300).abs() <= 1, "{x},{y}");
        let view = View::fitted((w, h), (800, 600));
        if view.x > 20.0 {   // a click on the black beside the picture
            send(WM_LBUTTONDOWN, MK_LBUTTON, at_point(5, h / 2));
            send(WM_LBUTTONUP, 0, at_point(5, h / 2));
            assert!(seen.presses.lock().unwrap().is_empty());
        }
        // The runtime's geometry doesn't shrink it; its menus follow the picture.
        (at.x, at.y) = (250, 200);
        compositor.show(77, 7, Kind::App, &title, at, true);
        compositor.show(78, 7, Kind::Menu, &format!("{title} menu"), Rect { x: 350, y: 280, w: 180, h: 120 }, true);
        let menu = find(&format!("{title} menu"));
        assert_eq!(rect(hwnd), full);
        let (r, scale) = (window_rect(menu), view.w / 800.0);
        assert!((r.left as f32 - (m.left as f32 + view.x + 100.0 * scale)).abs() <= 1.0);
        assert!((r.top as f32 - (m.top as f32 + view.y + 80.0 * scale)).abs() <= 1.0);
        compositor.close(78);
        sleep(Duration::from_millis(50));
        send(WM_KEYDOWN, VK_ESCAPE as u32, 0);
        send(WM_KEYUP, VK_ESCAPE as u32, 0);
        assert_eq!(rect(hwnd), original);
        for expected in [full, original] {   // macOS's green button
            send(WM_NCLBUTTONDOWN, HTMAXBUTTON, 0);
            assert_eq!(rect(hwnd), expected);
        }
        assert_eq!(*seen.fullscreen.lock().unwrap(), [true, false, true, false]);

        send(WM_RBUTTONDOWN, MK_RBUTTON, at_point(200, 100));
        send(WM_RBUTTONUP, 0, at_point(200, 100));
        send(WM_LBUTTONDBLCLK, MK_LBUTTON, at_point(200, 100));
        send(WM_LBUTTONUP, 0, at_point(200, 100));
        send(WM_NCRBUTTONDOWN, HTCAPTION, at_point(original.0 + 200, original.1 + 15));
        send(WM_NCRBUTTONUP, HTCAPTION, at_point(original.0 + 200, original.1 + 15));
        assert_eq!(*seen.presses.lock().unwrap(), [1, 0, 1]);
        // A click on the title bar of a window behind brings it forward, as one on its content does.
        compositor.show(79, 8, Kind::App, &format!("{title} front"), Rect { x: 300, y: 300, w: 300, h: 200 }, true);
        let front = find(&format!("{title} front"));
        compositor.activate(79);
        let foreground = |h: HWND| (0..100).any(|_| { sleep(Duration::from_millis(10)); unsafe { GetForegroundWindow() == h } });
        assert!(foreground(front));
        let release = hwnd as usize;   // what DragDetect waits for
        std::thread::spawn(move || { sleep(Duration::from_millis(200)); unsafe { PostMessageW(release as HWND, WM_LBUTTONUP, 0, 0); } });
        send(WM_NCLBUTTONDOWN, HTCAPTION, at_point(original.0 + 200, original.1 + 15));
        assert!(foreground(hwnd) && *seen.presses.lock().unwrap() == [1, 0, 1, 0]);
        compositor.close(79);

        compositor.set_scale(1.5);
        let scaled = (0..50).any(|_| { sleep(Duration::from_millis(10)); compositor.scale() == 1.5 && rect(hwnd).2 - rect(hwnd).0 == 1200 });
        assert!(scaled, "{:?}", rect(hwnd));
        // An edge: the window waits for the runtime's.
        let (from, before) = (cursor(), rect(hwnd));
        let by = if from.x > m.left + 100 { -30 } else { 30 };
        send(WM_NCLBUTTONDOWN, HTRIGHT, 0);
        unsafe { SetCursorPos(from.x + by, from.y); }
        send(WM_MOUSEMOVE, MK_LBUTTON, 0);
        send(WM_LBUTTONUP, 0, 0);
        unsafe { SetCursorPos(from.x, from.y); }
        let pulls = seen.pulls.lock().unwrap().clone();
        assert!(pulls.contains(&(WMSZ_RIGHT, (by * 2 / 3, 0), false)) && pulls.last().unwrap().2 && rect(hwnd) == before, "{pulls:?}");
        assert_eq!(compositor.list().len(), 1);
        compositor.stop();
        assert!(compositor.list().is_empty() && !compositor.close(77));
    }
}
