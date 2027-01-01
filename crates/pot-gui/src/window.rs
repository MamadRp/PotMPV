//! Real OS window backend built on winit + wgpu (Vulkan/GL on Linux).
//!
//! This replaces the old minifb presenter: frames are uploaded to a GPU
//! texture and drawn by a tiny WGSL shader, which gives hardware scaling,
//! vsync and — unlike minifb 0.27 — real fullscreen (`F`/`F11`).
//!
//! winit's event loop must own the thread it runs on, so it lives in a
//! dedicated window thread. The playback thread talks to it through a
//! shared slot holding only the newest frame plus a proxy used to wake the
//! loop. That keeps the player clock independent from the display and means
//! a slow GPU drops frames instead of stalling decode.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{
    ElementState, Event, KeyboardInput, MouseButton, MouseScrollDelta, VirtualKeyCode, WindowEvent,
};
use winit::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::{
    CursorIcon, Fullscreen, Icon, ResizeDirection, Window, WindowBuilder, WindowLevel,
};

use crate::bindings::Key;
use crate::sink::{FrameSink, PresentedFrame};

/// Messages the playback thread can post to the window loop.
#[derive(Debug)]
enum UserEvent {
    Wake,
    Title(String),
    ToggleFullscreen,
    Minimize,
    Maximize,
    Restore,
    ToggleMaximize,
    Drag,
    DragResize(ResizeDirection),
    CursorVisible(bool),
    AlwaysOnTop(bool),
    /// Resize the window to this physical inner size.
    Resize(u32, u32),
}

/// Window edge used to start a borderless resize drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    NW,
}

impl From<ResizeEdge> for ResizeDirection {
    fn from(edge: ResizeEdge) -> Self {
        match edge {
            ResizeEdge::N => ResizeDirection::North,
            ResizeEdge::NE => ResizeDirection::NorthEast,
            ResizeEdge::E => ResizeDirection::East,
            ResizeEdge::SE => ResizeDirection::SouthEast,
            ResizeEdge::S => ResizeDirection::South,
            ResizeEdge::SW => ResizeDirection::SouthWest,
            ResizeEdge::W => ResizeDirection::West,
            ResizeEdge::NW => ResizeDirection::NorthWest,
        }
    }
}

/// Mouse event delivered to the player thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseKind {
    Move,
    LeftDown,
    LeftUp,
    RightDown,
    RightUp,
    Wheel(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub x: f64,
    pub y: f64,
    pub kind: MouseKind,
}

/// State shared between the player thread and the window thread.
struct Shared {
    open: AtomicBool,
    size: Mutex<(u32, u32)>,
    keys: Mutex<Vec<Key>>,
    mouse: Mutex<Vec<MouseEvent>>,
    dropped: Mutex<Vec<std::path::PathBuf>>,
    cursor: Mutex<(f64, f64)>,
    /// Newest composed frame. The slot stays occupied until the window
    /// thread has taken it, which lets the player wait for the previous
    /// frame instead of overwriting one that has not been shown yet.
    latest: Mutex<Option<Arc<Vec<u32>>>>,
    /// Signalled when the window thread frees the frame slot.
    slot_freed: Condvar,
    proxy: Mutex<Option<EventLoopProxy<UserEvent>>>,
    fullscreen: AtomicBool,
    /// Window-manager always-on-top state (PotMPV's pin button).
    on_top: AtomicBool,
    /// Native X11 window id, used by the libmpv backend to parent its
    /// video child window.
    x11_window: AtomicU64,
    /// DPI scale reported by the window manager (1.0 = 96 dpi).
    scale: Mutex<f64>,
    /// Current monitor size in physical pixels, for fit-to-screen.
    monitor: Mutex<Option<(u32, u32)>>,
    ctrl: AtomicBool,
}

impl Shared {
    fn new(width: u32, height: u32) -> Self {
        Self {
            open: AtomicBool::new(true),
            size: Mutex::new((width, height)),
            keys: Mutex::new(Vec::new()),
            mouse: Mutex::new(Vec::new()),
            dropped: Mutex::new(Vec::new()),
            cursor: Mutex::new((0.0, 0.0)),
            latest: Mutex::new(None),
            slot_freed: Condvar::new(),
            proxy: Mutex::new(None),
            fullscreen: AtomicBool::new(false),
            on_top: AtomicBool::new(false),
            x11_window: AtomicU64::new(0),
            scale: Mutex::new(1.0),
            monitor: Mutex::new(None),
            ctrl: AtomicBool::new(false),
        }
    }

    fn set_scale(&self, scale: f64) {
        if let Ok(mut current) = self.scale.lock() {
            *current = scale.max(0.5);
        }
    }

    fn wake(&self) {
        if let Ok(guard) = self.proxy.lock() {
            if let Some(proxy) = guard.as_ref() {
                let _ = proxy.send_event(UserEvent::Wake);
            }
        }
    }

    fn send(&self, event: UserEvent) {
        if let Ok(guard) = self.proxy.lock() {
            if let Some(proxy) = guard.as_ref() {
                let _ = proxy.send_event(event);
            }
        }
    }

    fn push_key(&self, key: Key) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.push(key);
        }
    }

    fn set_size(&self, width: u32, height: u32) {
        if let Ok(mut size) = self.size.lock() {
            *size = (width, height);
        }
    }

    fn push_mouse(&self, x: f64, y: f64, kind: MouseKind) {
        if let Ok(mut mouse) = self.mouse.lock() {
            mouse.push(MouseEvent { x, y, kind });
        }
    }
}

/// A window that presents GPU frames and reports portable key presses.
pub struct WindowSink {
    shared: Arc<Shared>,
    width: u32,
    height: u32,
    /// Last frame as packed 0x00RRGGBB, retained for screenshots.
    buffer: Arc<Vec<u32>>,
    pressed: Vec<Key>,
    mouse: Vec<MouseEvent>,
    title: String,
    _thread: JoinHandle<()>,
}

impl WindowSink {
    /// Open a window of `width x height` with the given title.
    /// `decorations` asks the window manager for an OS title bar; skinned
    /// playback passes false because the `.dsf` chrome draws its own.
    pub fn new(
        title: &str,
        width: usize,
        height: usize,
        decorations: bool,
    ) -> Result<Self, String> {
        let width = width.max(1) as u32;
        let height = height.max(1) as u32;
        let shared = Arc::new(Shared::new(width, height));
        let thread_shared = Arc::clone(&shared);
        let title = title.to_string();
        let thread_title = title.clone();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let handle = thread::Builder::new()
            .name("pot-window".into())
            .spawn(move || {
                run_window_thread(
                    thread_title,
                    width,
                    height,
                    decorations,
                    thread_shared,
                    ready_tx,
                )
            })
            .map_err(|e| format!("cannot spawn window thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("window thread exited before initialising".into()),
        }

        Ok(Self {
            shared,
            width,
            height,
            buffer: Arc::new(vec![0; (width * height) as usize]),
            pressed: Vec::new(),
            mouse: Vec::new(),
            title,
            _thread: handle,
        })
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_title(&mut self, title: &str) {
        self.shared.send(UserEvent::Title(title.to_string()));
        self.title = title.to_string();
    }

    /// Toggle borderless fullscreen. Also bound to `F`/`F11` in the window
    /// thread, so it works even while the player is busy.
    pub fn toggle_fullscreen(&self) {
        self.shared.send(UserEvent::ToggleFullscreen);
    }

    pub fn minimize(&self) {
        self.shared.send(UserEvent::Minimize);
    }

    pub fn maximize(&self) {
        self.shared.send(UserEvent::Maximize);
    }

    pub fn restore(&self) {
        self.shared.send(UserEvent::Restore);
    }

    /// Maximize when normal, restore when already maximized.
    pub fn toggle_maximize(&self) {
        self.shared.send(UserEvent::ToggleMaximize);
    }

    /// Start a window-manager move drag (borderless title bar).
    pub fn drag(&self) {
        self.shared.send(UserEvent::Drag);
    }

    /// Start a window-manager resize drag from a borderless edge.
    pub fn drag_resize(&self, edge: ResizeEdge) {
        self.shared.send(UserEvent::DragResize(edge.into()));
    }

    pub fn is_fullscreen(&self) -> bool {
        self.shared.fullscreen.load(Ordering::Relaxed)
    }

    pub fn is_always_on_top(&self) -> bool {
        self.shared.on_top.load(Ordering::Relaxed)
    }

    /// Pin/unpin the window above other windows (PotMPV's on-top state).
    pub fn set_always_on_top(&self, on_top: bool) {
        self.shared.on_top.store(on_top, Ordering::Relaxed);
        self.shared.send(UserEvent::AlwaysOnTop(on_top));
    }

    pub fn toggle_always_on_top(&self) -> bool {
        let next = !self.is_always_on_top();
        self.set_always_on_top(next);
        next
    }

    /// Native X11 window id of the player frame, if this backend is X11.
    /// The libmpv backend parents its video surface to this window.
    pub fn xlib_window(&self) -> Option<u64> {
        let id = self.shared.x11_window.load(Ordering::Relaxed);
        (id != 0).then_some(id)
    }

    /// Show or hide the mouse pointer over the window (PotMPV hides it
    /// while video plays fullscreen).
    pub fn set_cursor_visible(&self, visible: bool) {
        self.shared.send(UserEvent::CursorVisible(visible));
    }

    /// The last presented surface, as packed 0x00RRGGBB pixels.
    pub fn pixels(&self) -> Option<&[u32]> {
        (self.width > 0 && self.height > 0).then_some(self.buffer.as_slice())
    }

    /// Poll native input. Returns false when the window was closed.
    pub fn poll(&mut self) -> bool {
        // Let the window thread process pending events (resize/close/keys)
        // even when the player is paused and not presenting frames.
        self.shared.wake();
        self.width = self.size().0 as u32;
        self.height = self.size().1 as u32;
        self.collect_keys();
        self.collect_mouse();
        self.shared.open.load(Ordering::Relaxed)
    }

    fn collect_keys(&mut self) {
        if let Ok(mut keys) = self.shared.keys.lock() {
            self.pressed.append(&mut keys);
        }
    }

    fn collect_mouse(&mut self) {
        if let Ok(mut mouse) = self.shared.mouse.lock() {
            self.mouse.append(&mut mouse);
        }
    }

    /// Take the mouse events received since the last call.
    pub fn drain_mouse(&mut self) -> Vec<MouseEvent> {
        self.collect_mouse();
        std::mem::take(&mut self.mouse)
    }

    /// Take files dropped onto the window since the last call.
    pub fn drain_dropped(&mut self) -> Vec<std::path::PathBuf> {
        if let Ok(mut dropped) = self.shared.dropped.lock() {
            return std::mem::take(&mut *dropped);
        }
        Vec::new()
    }

    /// Take the keys pressed since the last call.
    pub fn drain_keys(&mut self) -> Vec<Key> {
        self.collect_keys();
        std::mem::take(&mut self.pressed)
    }

    /// Current surface size in physical pixels (after a user resize).
    pub fn size(&self) -> (usize, usize) {
        let (w, h) = self
            .shared
            .size
            .lock()
            .map(|s| *s)
            .unwrap_or((self.width, self.height));
        (w as usize, h as usize)
    }

    /// DPI scale of the window (1.0 = 96 dpi, 1.3 = 130%).
    pub fn scale_factor(&self) -> f64 {
        self.shared.scale.lock().map(|s| *s).unwrap_or(1.0)
    }

    /// Resize the window to a physical inner size (video-fit sizing).
    /// The window thread un-maximizes first; fullscreen is left alone
    /// by callers checking `is_fullscreen`.
    pub fn resize_to(&self, width: u32, height: u32) {
        self.shared
            .send(UserEvent::Resize(width.max(1), height.max(1)));
    }

    /// Current monitor size in physical pixels, once the window
    /// thread has reported it.
    pub fn monitor_size(&self) -> Option<(u32, u32)> {
        self.shared.monitor.lock().ok().and_then(|m| *m)
    }

    /// Whether the window was closed by the user.
    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }
}

impl FrameSink for WindowSink {
    fn present(&mut self, frame: PresentedFrame) -> bool {
        if !self.is_open() {
            return false;
        }
        let (w, h) = self.size();
        if (w, h) != (frame.width as usize, frame.height as usize) {
            // The window was resized: tell the player to recompose at the
            // new size instead of stretching this frame.
            return false;
        }
        if frame.pixels.len() != w * h {
            return false;
        }
        // Wait for the window thread to consume the previous frame. With
        // FIFO present this lands exactly on the next vblank, so the player
        // renders one frame per refresh instead of overwriting frames that
        // were never displayed (the old source of 60 fps judder).
        let mut slot = match self.shared.latest.lock() {
            Ok(s) => s,
            Err(_) => return false,
        };
        while slot.is_some() && self.is_open() {
            match self
                .shared
                .slot_freed
                .wait_timeout(slot, Duration::from_millis(100))
            {
                Ok((guard, _)) => slot = guard,
                Err(_) => return false,
            }
        }
        if !self.is_open() {
            return false;
        }
        self.width = frame.width;
        self.height = frame.height;
        let pixels = Arc::new(frame.pixels);
        self.buffer = Arc::clone(&pixels);
        *slot = Some(pixels);
        drop(slot);
        self.shared.wake();
        true
    }

    fn resize(&mut self, width: u32, height: u32) {
        let _ = (width, height);
    }

    fn wait_ready(&mut self) -> bool {
        self.poll()
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }
}

/// PM monogram window icon, drawn procedurally (same geometry as
/// assets/logo.svg) so the taskbar/titlebar never shows a generic icon.
fn potmpv_icon() -> Option<Icon> {
    const N: u32 = 64;
    let mut rgba = vec![0u8; (N * N * 4) as usize];
    let inside = |x: f32, y: f32, pts: &[(f32, f32)]| -> bool {
        let mut c = false;
        let mut j = pts.len() - 1;
        for i in 0..pts.len() {
            let (xi, yi) = pts[i];
            let (xj, yj) = pts[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                c = !c;
            }
            j = i;
        }
        c
    };
    // logo.svg viewBox 512: M polygon, P frame, yellow triangle.
    let m = [
        (150., 442.),
        (150., 240.),
        (205., 240.),
        (256., 332.),
        (307., 240.),
        (362., 240.),
        (362., 442.),
        (307., 442.),
        (307., 322.),
        (256., 398.),
        (205., 322.),
        (205., 442.),
    ];
    let tri = [(222., 140.), (222., 200.), (284., 170.)];
    for py in 0..N {
        for px in 0..N {
            // 2x2 supersample
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..2 {
                for sx in 0..2 {
                    let x = (px as f32 + 0.25 + 0.5 * sx as f32) * 512.0 / N as f32;
                    let y = (py as f32 + 0.25 + 0.5 * sy as f32) * 512.0 / N as f32;
                    // rounded rect bg
                    let (dx, dy) = ((x - 256.).abs() - 152., (y - 256.).abs() - 152.);
                    let bg =
                        dx.max(dy) < 96. && (dx < 0. || dy < 0. || dx * dx + dy * dy < 96. * 96.);
                    let p_frame = (150. <= x && x <= 362. && 70. <= y && y <= 270.)
                        && !(205. < x && x < 307. && 125. < y && y < 215.);
                    let (cr, cg, cb, ca) = if inside(x, y, &tri) {
                        (242, 182, 50, 255)
                    } else if p_frame || inside(x, y, &m) {
                        (255, 255, 255, 255)
                    } else if bg {
                        (17, 17, 19, 255)
                    } else {
                        (0, 0, 0, 0)
                    };
                    r += cr;
                    g += cg;
                    b += cb;
                    a += ca;
                }
            }
            let i = ((py * N + px) * 4) as usize;
            rgba[i] = (r / 4) as u8;
            rgba[i + 1] = (g / 4) as u8;
            rgba[i + 2] = (b / 4) as u8;
            rgba[i + 3] = (a / 4) as u8;
        }
    }
    Icon::from_rgba(rgba, N, N).ok()
}

// ---------------------------------------------------------------------------
// Window thread
// ---------------------------------------------------------------------------

fn run_window_thread(
    title: String,
    width: u32,
    height: u32,
    decorations: bool,
    shared: Arc<Shared>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    // The player runs its decode loop on the main thread; the window gets
    // its own thread. winit requires opting in to off-main-thread loops.
    builder.with_any_thread(true);
    // The video surface and overlays are X11 child windows and libmpv
    // embeds via `wid`, so on a Wayland session we must run under
    // XWayland. Without this winit opens a native Wayland window,
    // xlib_window() is None and playback silently degrades to the
    // legacy pipeline. Only force X11 when a DISPLAY exists.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some() {
        builder.with_x11();
    }
    let event_loop = builder.build();
    if let Ok(mut proxy) = shared.proxy.lock() {
        *proxy = Some(event_loop.create_proxy());
    }

    let mut wb = WindowBuilder::new()
        .with_title(&title)
        .with_window_icon(potmpv_icon());
    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::WindowBuilderExtX11;
        wb = wb.with_name("potmpv", "PotMPV");
    }
    let window = match wb
        .with_inner_size(LogicalSize::new(width as f64, height as f64))
        .with_min_inner_size(LogicalSize::new(480.0, 320.0))
        .with_resizable(true)
        .with_decorations(decorations)
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            let _ = ready.send(Err(format!("cannot open window: {e}")));
            return;
        }
    };

    let mut app = match GpuPresenter::new(window, Arc::clone(&shared)) {
        Ok(a) => a,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let size = app.window.inner_size();
    shared.set_size(size.width.max(1), size.height.max(1));
    shared.set_scale(app.window.scale_factor());
    update_monitor(&app.window, &shared);
    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::WindowExtX11;
        if let Some(id) = app.window.xlib_window() {
            shared.x11_window.store(id as u64, Ordering::Relaxed);
        }
    }
    let _ = ready.send(Ok(()));

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Wake) => {
                update_monitor(&app.window, &shared);
                // Some X11/WM combinations resize the native window without
                // winit emitting `Resized` (observed with Muffin). Re-check
                // the real size on every wake so the skin and the embedded
                // video child follow the window.
                let size = app.window.inner_size();
                let current = shared.size.lock().map(|s| *s).unwrap_or((0, 0));
                if size.width > 0 && size.height > 0 && (size.width, size.height) != current {
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!(
                            "pot: wake resize {}x{} (was {}x{})",
                            size.width, size.height, current.0, current.1
                        );
                    }
                    shared.set_size(size.width, size.height);
                    app.resize(size.width, size.height);
                }
                // Only present when the player queued a new composed frame.
                // Waking the loop does not mean the skin changed; presenting
                // the same texture at >100 Hz steals GPU time from libmpv's
                // video surface and shows up as dropped video frames.
                let pending = shared
                    .latest
                    .lock()
                    .map(|slot| slot.is_some())
                    .unwrap_or(false);
                if pending {
                    app.redraw();
                }
            }
            Event::UserEvent(UserEvent::Title(title)) => app.window.set_title(&title),
            Event::UserEvent(UserEvent::ToggleFullscreen) => app.toggle_fullscreen(),
            Event::UserEvent(UserEvent::Minimize) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window minimize");
                }
                app.window.set_minimized(true);
            }
            Event::UserEvent(UserEvent::Maximize) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window maximize");
                }
                app.window.set_maximized(true);
            }
            Event::UserEvent(UserEvent::Restore) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window restore");
                }
                app.window.set_maximized(false);
            }
            Event::UserEvent(UserEvent::ToggleMaximize) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window toggle-maximize");
                }
                let maximized = app.window.is_maximized();
                app.window.set_maximized(!maximized);
            }
            Event::UserEvent(UserEvent::Drag) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window drag");
                }
                let _ = app.window.drag_window();
            }
            Event::UserEvent(UserEvent::DragResize(direction)) => {
                if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                    eprintln!("pot: window resize {direction:?}");
                }
                let _ = app.window.drag_resize_window(direction);
            }
            Event::UserEvent(UserEvent::CursorVisible(visible)) => {
                app.window.set_cursor_visible(visible);
            }
            Event::UserEvent(UserEvent::Resize(width, height)) => {
                if !app.fullscreen {
                    if app.window.is_maximized() {
                        app.window.set_maximized(false);
                    }
                    app.window.set_inner_size(PhysicalSize::new(width, height));
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!("pot: window resize_to {width}x{height}");
                    }
                }
            }
            Event::UserEvent(UserEvent::AlwaysOnTop(on_top)) => {
                app.window.set_window_level(if on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                });
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::DroppedFile(path) => {
                    if let Ok(mut dropped) = shared.dropped.lock() {
                        dropped.push(path);
                    }
                }
                WindowEvent::CloseRequested => {
                    shared.open.store(false, Ordering::Relaxed);
                    *control_flow = ControlFlow::Exit;
                }
                WindowEvent::Resized(size) => {
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!("pot: window resized {}x{}", size.width, size.height);
                    }
                    shared.set_size(size.width.max(1), size.height.max(1));
                    app.resize(size.width, size.height);
                    app.redraw();
                }
                WindowEvent::ScaleFactorChanged { new_inner_size, .. } => {
                    shared.set_scale(app.window.scale_factor());
                    shared.set_size(new_inner_size.width.max(1), new_inner_size.height.max(1));
                    app.resize(new_inner_size.width, new_inner_size.height);
                    app.redraw();
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if let Ok(mut cursor) = shared.cursor.lock() {
                        *cursor = (position.x, position.y);
                    }
                    // Resize cursors on the borderless edges/corners.
                    if !app.fullscreen {
                        let size = app.window.inner_size();
                        let (w, h) = (size.width as f64, size.height as f64);
                        let m = 8.0;
                        let (l, r) = (position.x < m, position.x >= w - m);
                        let (t, b) = (position.y < m, position.y >= h - m);
                        let icon = match (l, r, t, b) {
                            (true, _, true, _) | (_, true, _, true) => CursorIcon::NwseResize,
                            (_, true, true, _) | (true, _, _, true) => CursorIcon::NeswResize,
                            (true, ..) | (_, true, ..) => CursorIcon::EwResize,
                            (_, _, true, _) | (_, _, _, true) => CursorIcon::NsResize,
                            _ => CursorIcon::Default,
                        };
                        app.window.set_cursor_icon(icon);
                    }
                    shared.push_mouse(position.x, position.y, MouseKind::Move);
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let (x, y) = shared.cursor.lock().map(|c| *c).unwrap_or((0.0, 0.0));
                    let kind = match (button, state) {
                        (MouseButton::Left, ElementState::Pressed) => MouseKind::LeftDown,
                        (MouseButton::Left, ElementState::Released) => MouseKind::LeftUp,
                        (MouseButton::Right, ElementState::Pressed) => MouseKind::RightDown,
                        (MouseButton::Right, ElementState::Released) => MouseKind::RightUp,
                        _ => return,
                    };
                    shared.push_mouse(x, y, kind);
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let (x, y) = shared.cursor.lock().map(|c| *c).unwrap_or((0.0, 0.0));
                    let amount = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / 50.0,
                    };
                    shared.push_mouse(x, y, MouseKind::Wheel(amount));
                }
                WindowEvent::ModifiersChanged(mods) => {
                    shared.ctrl.store(mods.ctrl(), Ordering::Relaxed);
                }
                WindowEvent::ReceivedCharacter(c) => {
                    if shared.ctrl.load(Ordering::Relaxed)
                        && (c == 'v' || c == 'V' || c == '\u{16}')
                    {
                        shared.push_key(Key::Paste);
                    } else if !c.is_control() {
                        shared.push_key(Key::Char(c));
                    }
                }
                WindowEvent::KeyboardInput {
                    input:
                        KeyboardInput {
                            state: ElementState::Pressed,
                            virtual_keycode: Some(key),
                            ..
                        },
                    ..
                } => {
                    // Printable characters arrive via ReceivedCharacter;
                    // only special keys are mapped here to avoid doubles.
                    if matches!(
                        key,
                        VirtualKeyCode::Space
                            | VirtualKeyCode::Left
                            | VirtualKeyCode::Right
                            | VirtualKeyCode::Up
                            | VirtualKeyCode::Down
                            | VirtualKeyCode::PageUp
                            | VirtualKeyCode::PageDown
                            | VirtualKeyCode::Home
                            | VirtualKeyCode::End
                            | VirtualKeyCode::Return
                            | VirtualKeyCode::Escape
                            | VirtualKeyCode::Tab
                            | VirtualKeyCode::Back
                            | VirtualKeyCode::Delete
                            | VirtualKeyCode::F3
                            | VirtualKeyCode::F4
                            | VirtualKeyCode::F5
                            | VirtualKeyCode::F6
                            | VirtualKeyCode::F11
                    ) {
                        if let Some(key) = map_key(key) {
                            shared.push_key(key);
                        }
                    }
                }
                _ => {}
            },
            Event::RedrawRequested(_) => app.redraw(),
            Event::LoopDestroyed => shared.open.store(false, Ordering::Relaxed),
            _ => {}
        }
    });
}


fn update_monitor(window: &Window, shared: &Shared) {
    if let Some(monitor) = window.current_monitor() {
        let size = monitor.size();
        if size.width > 0 && size.height > 0 {
            if let Ok(mut slot) = shared.monitor.lock() {
                *slot = Some((size.width, size.height));
            }
        }
    }
}

/// Smallest window the skin stays usable at (matches min inner size).
pub const MIN_WINDOW: (u32, u32) = (480, 320);

/// Window size that shows the whole video at its natural size, scaled
/// down (never up) to fit the screen with a margin for the taskbar /
/// desktop chrome. `chrome_h` is the skin height around the video
/// (title + bottom bars), so the video area keeps the exact aspect:
/// no cropping, no half display. Pure math, unit-tested.
pub fn fit_window_size(
    video_w: u32,
    video_h: u32,
    screen_w: u32,
    screen_h: u32,
    chrome_h: u32,
) -> (u32, u32) {
    percent_window_size(video_w, video_h, 100, screen_w, screen_h, chrome_h)
}

/// Window size at `percent` of the video's natural size (50/100/150/
/// 200), capped so the whole window still fits the screen; percent 0
/// means fit-to-screen (as large as the screen allows). Aspect of the
/// video area is always preserved.
pub fn percent_window_size(
    video_w: u32,
    video_h: u32,
    percent: u32,
    screen_w: u32,
    screen_h: u32,
    chrome_h: u32,
) -> (u32, u32) {
    if video_w == 0 || video_h == 0 || screen_w == 0 || screen_h == 0 {
        return MIN_WINDOW;
    }
    // Leave room for the taskbar/panel and a little breathing space.
    let avail_w = screen_w.saturating_sub(32).max(MIN_WINDOW.0);
    let avail_h = screen_h
        .saturating_sub(72)
        .saturating_sub(chrome_h)
        .max(MIN_WINDOW.1.saturating_sub(chrome_h).max(120));
    let fit_scale = (avail_w as f64 / video_w as f64).min(avail_h as f64 / video_h as f64);
    let scale = if percent == 0 {
        fit_scale
    } else {
        (percent as f64 / 100.0).min(fit_scale)
    };
    let w = (video_w as f64 * scale).round() as u32;
    let h = (video_h as f64 * scale).round() as u32 + chrome_h;
    (
        w.clamp(MIN_WINDOW.0, screen_w.max(MIN_WINDOW.0)),
        h.clamp(MIN_WINDOW.1, screen_h.max(MIN_WINDOW.1)),
    )
}

#[cfg(test)]
mod sizing_tests {
    use super::{fit_window_size, percent_window_size};

    #[test]
    fn natural_size_when_it_fits() {
        // 720p video on a 1080p screen: window = video + chrome.
        assert_eq!(fit_window_size(1280, 720, 1920, 1080, 90), (1280, 810));
    }

    #[test]
    fn oversized_video_scales_down_to_screen() {
        // 4K video on 1080p: whole picture visible, aspect kept,
        // window inside the screen with margin.
        let (w, h) = fit_window_size(3840, 2160, 1920, 1080, 90);
        assert!(w <= 1920 - 32 && h <= 1080 - 72, "{w}x{h}");
        let video_h = h - 90;
        assert!((w as f64 / video_h as f64 - 16.0 / 9.0).abs() < 0.02);
    }

    #[test]
    fn portrait_video_fits_by_height() {
        let (w, h) = fit_window_size(1080, 1920, 1920, 1080, 90);
        assert!(h <= 1080 - 72 && w < 1080, "{w}x{h}");
        assert!((w as f64 / (h - 90) as f64 - 1080.0 / 1920.0).abs() < 0.02);
    }

    #[test]
    fn percent_sizes_and_cap() {
        assert_eq!(percent_window_size(1280, 720, 50, 1920, 1080, 90), (640, 450));
        assert_eq!(percent_window_size(1280, 720, 100, 1920, 1080, 90), (1280, 810));
        // 200% would overflow: capped to fit the screen.
        let (w, h) = percent_window_size(1280, 720, 200, 1920, 1080, 90);
        assert!(w <= 1920 - 32 && h <= 1080 - 72, "{w}x{h}");
        // Fit-to-screen grows a small video to fill the screen.
        let (w, h) = percent_window_size(640, 360, 0, 1920, 1080, 90);
        assert!(w > 1500 && h <= 1080 - 72, "{w}x{h}");
    }

    #[test]
    fn degenerate_inputs_stay_usable() {
        assert_eq!(fit_window_size(0, 0, 1920, 1080, 90), (480, 320));
        let (w, h) = percent_window_size(320, 240, 50, 1920, 1080, 90);
        assert!(w >= 480 && h >= 320, "{w}x{h}");
    }
}

/// GPU surface + texture + pipeline owned by the window thread.
struct GpuPresenter {
    window: Window,
    surface: wgpu::Surface,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    upload: Vec<u8>,
    shared: Arc<Shared>,
    fullscreen: bool,
}

impl GpuPresenter {
    fn new(window: Window, shared: Arc<Shared>) -> Result<Self, String> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
            ..Default::default()
        });
        // Safety: the window outlives the surface, which is owned by this
        // struct on the same thread.
        let surface = unsafe { instance.create_surface(&window) }
            .map_err(|e| format!("cannot create GPU surface: {e}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| {
            "no Vulkan/OpenGL adapter found (install mesa-vulkan-drivers or a GPU driver)"
                .to_string()
        })?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("pot-device"),
                features: wgpu::Features::empty(),
                limits: wgpu::Limits::default(),
            },
            None,
        ))
        .map_err(|e| format!("cannot create GPU device: {e}"))?;

        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| "GPU surface has no supported configuration".to_string())?;
        let caps = surface.get_capabilities(&adapter);
        // Prefer a non-sRGB BGRA target: the composed pixels are already
        // display-referred sRGB, and an sRGB surface would gamma them twice.
        config.format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm)
            .or_else(|| caps.formats.iter().copied().find(|f| !f.is_srgb()))
            .unwrap_or(caps.formats[0]);
        // Mesa's X11 FIFO path stalls/drops every frame on this stack; the
        // skin thread must never block in present or input stops flowing.
        // Mailbox keeps vsync without blocking, Immediate is the fallback.
        config.present_mode = [
            wgpu::PresentMode::Mailbox,
            wgpu::PresentMode::Immediate,
            wgpu::PresentMode::Fifo,
        ]
        .into_iter()
        .find(|mode| caps.present_modes.contains(mode))
        .unwrap_or(caps.present_modes[0]);
        config.width = width;
        config.height = height;
        if std::env::var_os("POT_DEBUG_INPUT").is_some() {
            eprintln!("pot: surface present mode {:?}", config.present_mode);
        }
        surface.configure(&device, &config);

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pot-frame-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pot-frame-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pot-frame-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pot-frame-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pot-frame-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
        });

        let (texture, bind_group) =
            create_target(&device, &bind_group_layout, &sampler, width, height);
        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group_layout,
            sampler,
            texture,
            bind_group,
            upload: Vec::new(),
            shared,
            fullscreen: false,
        })
    }

    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        self.shared
            .fullscreen
            .store(self.fullscreen, Ordering::Relaxed);
        if self.fullscreen {
            self.window
                .set_fullscreen(Some(Fullscreen::Borderless(None)));
        } else {
            self.window.set_fullscreen(None);
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if (width, height) == (self.config.width, self.config.height) {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        let (texture, bind_group) = create_target(
            &self.device,
            &self.bind_group_layout,
            &self.sampler,
            width,
            height,
        );
        self.texture = texture;
        self.bind_group = bind_group;
    }

    fn redraw(&mut self) {
        let dbg = std::env::var_os("POT_DEBUG_INPUT").is_some();
        if dbg {
            eprintln!("pot: redraw start");
        }
        let frame = self
            .shared
            .latest
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(pixels) = frame {
            let expected = (self.config.width as usize) * (self.config.height as usize);
            if pixels.len() == expected {
                self.upload_frame(&pixels);
            }
        }
        self.render();
        if dbg {
            eprintln!("pot: redraw end");
        }
        // The player may now compose the next frame.
        self.shared.slot_freed.notify_all();
    }

    fn upload_frame(&mut self, pixels: &[u32]) {
        let width = self.config.width;
        let height = self.config.height;
        let bytes: &[u8] = bytemuck::cast_slice(pixels);
        let unpadded = (width * 4) as usize;
        let padded = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let (data, bytes_per_row) = if padded == unpadded {
            (bytes, unpadded as u32)
        } else {
            self.upload.clear();
            self.upload.reserve(padded * height as usize);
            for row in bytes.chunks_exact(unpadded) {
                self.upload.extend_from_slice(row);
                self.upload
                    .resize(self.upload.len() + (padded - unpadded), 0);
            }
            (self.upload.as_slice(), padded as u32)
        };
        self.queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    fn render(&mut self) {
        let dbg = std::env::var_os("POT_DEBUG_INPUT").is_some();
        if dbg {
            eprintln!("pot: present start");
        }
        let output = match self.surface.get_current_texture() {
            Ok(t) => t,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            Err(_) => return,
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pot-frame-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pot-frame-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: true,
                    },
                })],
                depth_stencil_attachment: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        output.present();
        if dbg {
            eprintln!("pot: present end");
        }
    }
}

fn create_target(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pot-frame-texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pot-frame-bind-group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

fn map_key(key: VirtualKeyCode) -> Option<Key> {
    Some(match key {
        VirtualKeyCode::Space => Key::Space,
        VirtualKeyCode::Left => Key::Left,
        VirtualKeyCode::Right => Key::Right,
        VirtualKeyCode::Up => Key::Up,
        VirtualKeyCode::Down => Key::Down,
        VirtualKeyCode::PageUp => Key::PageUp,
        VirtualKeyCode::PageDown => Key::PageDown,
        VirtualKeyCode::Home => Key::Home,
        VirtualKeyCode::End => Key::End,
        VirtualKeyCode::Return => Key::Enter,
        VirtualKeyCode::Escape => Key::Escape,
        VirtualKeyCode::Tab => Key::Tab,
        VirtualKeyCode::Back => Key::Backspace,
        VirtualKeyCode::Delete => Key::Delete,
        VirtualKeyCode::F => Key::F,
        VirtualKeyCode::F3 => Key::F3,
        VirtualKeyCode::F4 => Key::F4,
        VirtualKeyCode::F5 => Key::F5,
        VirtualKeyCode::F6 => Key::F6,
        VirtualKeyCode::F11 => Key::F11,
        VirtualKeyCode::Minus => Key::Char('-'),
        VirtualKeyCode::Equals => Key::Char('+'),
        VirtualKeyCode::LBracket => Key::Char('['),
        VirtualKeyCode::RBracket => Key::Char(']'),
        VirtualKeyCode::Comma => Key::Char(','),
        VirtualKeyCode::Period => Key::Char('.'),
        VirtualKeyCode::A => Key::Char('a'),
        VirtualKeyCode::B => Key::Char('b'),
        VirtualKeyCode::C => Key::Char('c'),
        VirtualKeyCode::D => Key::Char('d'),
        VirtualKeyCode::E => Key::Char('e'),
        VirtualKeyCode::G => Key::Char('g'),
        VirtualKeyCode::H => Key::Char('h'),
        VirtualKeyCode::I => Key::Char('i'),
        VirtualKeyCode::J => Key::Char('j'),
        VirtualKeyCode::K => Key::Char('k'),
        VirtualKeyCode::L => Key::Char('l'),
        VirtualKeyCode::M => Key::Char('m'),
        VirtualKeyCode::N => Key::Char('n'),
        VirtualKeyCode::O => Key::Char('o'),
        VirtualKeyCode::P => Key::Char('p'),
        VirtualKeyCode::Q => Key::Char('q'),
        VirtualKeyCode::R => Key::Char('r'),
        VirtualKeyCode::S => Key::Char('s'),
        VirtualKeyCode::T => Key::Char('t'),
        VirtualKeyCode::U => Key::Char('u'),
        VirtualKeyCode::V => Key::Char('v'),
        VirtualKeyCode::W => Key::Char('w'),
        VirtualKeyCode::X => Key::Char('x'),
        VirtualKeyCode::Y => Key::Char('y'),
        VirtualKeyCode::Z => Key::Char('z'),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letter_and_transport_keys_map() {
        assert_eq!(map_key(VirtualKeyCode::S), Some(Key::Char('s')));
        assert_eq!(map_key(VirtualKeyCode::F11), Some(Key::F11));
        assert_eq!(map_key(VirtualKeyCode::Space), Some(Key::Space));
        assert_eq!(map_key(VirtualKeyCode::Minus), Some(Key::Char('-')));
        assert_eq!(map_key(VirtualKeyCode::Comma), Some(Key::Char(',')));
        assert_eq!(map_key(VirtualKeyCode::Period), Some(Key::Char('.')));
    }

    #[test]
    fn unmapped_keys_are_ignored() {
        assert_eq!(map_key(VirtualKeyCode::F1), None);
        assert_eq!(map_key(VirtualKeyCode::LShift), None);
    }
}
