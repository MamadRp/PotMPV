//! An X11 child window that an external video renderer (libmpv) can draw
//! into, positioned inside the skinned player window.
//!
//! PotMPV's own video surface is a native child window of its skin frame;
//! this is the Linux equivalent. The child is input-transparent through the
//! XFixes `ShapeInput` region, so every click and key keeps reaching the
//! skin window and the player's own hotkey handling.

use std::os::raw::{c_int, c_void};

use x11_dl::xfixes::Xlib as Xfixes;
use x11_dl::xlib::{Display, Window as XWindow, XWindowAttributes, Xlib, ZPixmap, GC};

/// Shape kind used by XFixes for the input region.
const SHAPE_INPUT: c_int = 2;

/// A black X11 child window placed over the skin's video cut-out.
pub struct VideoWindow {
    xlib: Xlib,
    xfixes: Option<Xfixes>,
    display: *mut Display,
    window: XWindow,
    parent: XWindow,
    rect: (i32, i32, u32, u32),
    visible: bool,
}

impl VideoWindow {
    /// Create a child of `parent` (the winit X11 window id). The child starts
    /// hidden; call [`VideoWindow::set_rect`] and [`VideoWindow::set_visible`].
    pub fn new(parent: u64) -> Result<Self, String> {
        let xlib = Xlib::open().map_err(|e| format!("cannot load libX11: {e}"))?;
        let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
        if display.is_null() {
            return Err("cannot open X11 display".into());
        }
        let xfixes = Xfixes::open().ok();
        let black = unsafe { (xlib.XBlackPixel)(display, (xlib.XDefaultScreen)(display)) };
        let window = unsafe {
            (xlib.XCreateSimpleWindow)(display, parent as XWindow, 0, 0, 16, 16, 0, black, black)
        };
        if window == 0 {
            unsafe { (xlib.XCloseDisplay)(display) };
            return Err("cannot create video child window".into());
        }
        unsafe {
            let title = b"PotMPV video\0";
            (xlib.XStoreName)(display, window, title.as_ptr() as *const _);
        }
        let mut video = Self {
            xlib,
            xfixes,
            display,
            window,
            parent: parent as XWindow,
            rect: (0, 0, 16, 16),
            visible: false,
        };
        video.make_input_transparent();
        // libmpv checks whether its parent is mapped when the video output
        // is created; if not, it keeps its own Vulkan window unmapped.
        video.set_visible(true);
        unsafe { (video.xlib.XSync)(display, 0) };
        Ok(video)
    }

    /// X11 window id to hand to libmpv's `wid` option.
    pub fn id(&self) -> u64 {
        self.window as u64
    }

    /// Move and resize the video surface. Coordinates are relative to the
    /// skinned window's client area.
    pub fn set_rect(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.rect == (x, y, width, height) {
            return;
        }
        self.rect = (x, y, width, height);
        unsafe {
            (self.xlib.XMoveResizeWindow)(self.display, self.window, x, y, width, height);
            (self.xlib.XFlush)(self.display);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        unsafe {
            if visible {
                (self.xlib.XMapRaised)(self.display, self.window);
                (self.xlib.XRaiseWindow)(self.display, self.window);
            } else {
                (self.xlib.XUnmapWindow)(self.display, self.window);
            }
            (self.xlib.XFlush)(self.display);
        }
    }

    /// Keep the surface above any other child the skin window may create.
    pub fn raise(&mut self) {
        unsafe {
            (self.xlib.XRaiseWindow)(self.display, self.window);
            (self.xlib.XFlush)(self.display);
        }
    }

    fn is_viewable(&self, window: XWindow) -> bool {
        // SAFETY: attrs is fully overwritten by XGetWindowAttributes on
        // success; map_state 2 == IsViewable.
        let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
        let ok = unsafe { (self.xlib.XGetWindowAttributes)(self.display, window, &mut attrs) };
        ok != 0 && attrs.map_state == 2
    }

    /// Block until both the skin frame and this child are actually
    /// viewable (mapped and exposed by the server), or `timeout` passes.
    ///
    /// libmpv creates its Vulkan/EGL window asynchronously inside this
    /// child. If the video output initialises before the parent frame is
    /// exposed, Mesa can hand it a surface that presents black frames
    /// forever (audio and position advance; a seek forces a redraw and
    /// the picture appears). Waiting for IsViewable on both windows and
    /// raising/syncing before `loadfile` removes that startup race.
    pub fn wait_viewable(&mut self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            self.set_visible(true);
            self.raise();
            unsafe { (self.xlib.XSync)(self.display, 0) };
            if self.is_viewable(self.parent) && self.is_viewable(self.window) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Reapply the empty input region to this window and every descendant.
    /// libmpv creates its own Vulkan window inside the child, and that
    /// window would otherwise swallow clicks meant for the skin controls.
    pub fn refresh_input_shape(&mut self) {
        self.apply_input_shape(self.window);
        unsafe { (self.xlib.XFlush)(self.display) };
    }

    fn apply_input_shape(&self, window: XWindow) {
        self.set_input_region(window);
        let mut root: XWindow = 0;
        let mut parent: XWindow = 0;
        let mut children: *mut XWindow = std::ptr::null_mut();
        let mut count: std::os::raw::c_uint = 0;
        let ok = unsafe {
            (self.xlib.XQueryTree)(
                self.display,
                window,
                &mut root,
                &mut parent,
                &mut children,
                &mut count,
            )
        };
        if ok != 0 && !children.is_null() {
            for i in 0..count as usize {
                let child = unsafe { *children.add(i) };
                self.apply_input_shape(child);
            }
            unsafe { (self.xlib.XFree)(children as *mut c_void) };
        }
    }

    fn set_input_region(&self, window: XWindow) {
        let Some(xf) = self.xfixes.as_ref() else {
            return;
        };
        unsafe {
            let region = (xf.XFixesCreateRegion)(self.display, std::ptr::null_mut(), 0);
            if region != 0 {
                (xf.XFixesSetWindowShapeRegion)(self.display, window, SHAPE_INPUT, 0, 0, region);
                (xf.XFixesDestroyRegion)(self.display, region);
            }
        }
    }

    /// Empty XFixes input region: the child never receives pointer events,
    /// so the skin window underneath keeps them (PotMPV behaviour).
    fn make_input_transparent(&mut self) {
        let Some(xf) = self.xfixes.as_ref() else {
            return;
        };
        unsafe {
            let region = (xf.XFixesCreateRegion)(self.display, std::ptr::null_mut(), 0);
            if region != 0 {
                (xf.XFixesSetWindowShapeRegion)(
                    self.display,
                    self.window,
                    SHAPE_INPUT,
                    0,
                    0,
                    region,
                );
                (xf.XFixesDestroyRegion)(self.display, region);
            }
        }
    }
}

impl Drop for VideoWindow {
    fn drop(&mut self) {
        unsafe {
            (self.xlib.XDestroyWindow)(self.display, self.window);
            (self.xlib.XFlush)(self.display);
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}

/// A small child window for transient UI that must appear above the native
/// video surface: the main menu (and later tooltips/popups).
///
/// The window is input-transparent through XFixes, so all pointer events keep
/// reaching the player's winit window and the existing hit-testing decides
/// what was clicked. It is a sibling of [`VideoWindow`], raised above it.
pub struct OverlayWindow {
    xlib: Xlib,
    xfixes: Option<Xfixes>,
    display: *mut Display,
    window: XWindow,
    gc: GC,
    rect: (i32, i32, u32, u32),
    visible: bool,
}

impl OverlayWindow {
    pub fn new(parent: u64) -> Result<Self, String> {
        let xlib = Xlib::open().map_err(|e| format!("cannot load libX11: {e}"))?;
        let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
        if display.is_null() {
            return Err("cannot open X11 display".into());
        }
        let xfixes = Xfixes::open().ok();
        let screen = unsafe { (xlib.XDefaultScreen)(display) };
        let black = unsafe { (xlib.XBlackPixel)(display, screen) };
        let window = unsafe {
            (xlib.XCreateSimpleWindow)(display, parent as XWindow, 0, 0, 1, 1, 0, black, black)
        };
        if window == 0 {
            unsafe { (xlib.XCloseDisplay)(display) };
            return Err("cannot create overlay window".into());
        }
        let gc = unsafe { (xlib.XCreateGC)(display, window, 0, std::ptr::null_mut()) };
        let overlay = Self {
            xlib,
            xfixes,
            display,
            window,
            gc,
            rect: (0, 0, 1, 1),
            visible: false,
        };
        overlay.apply_input_shape(window);
        Ok(overlay)
    }

    pub fn set_rect(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.rect == (x, y, width, height) {
            return;
        }
        self.rect = (x, y, width, height);
        unsafe {
            (self.xlib.XMoveResizeWindow)(self.display, self.window, x, y, width, height);
            (self.xlib.XFlush)(self.display);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            if visible {
                self.raise();
            }
            return;
        }
        self.visible = visible;
        unsafe {
            if visible {
                (self.xlib.XMapRaised)(self.display, self.window);
                (self.xlib.XRaiseWindow)(self.display, self.window);
            } else {
                (self.xlib.XUnmapWindow)(self.display, self.window);
            }
            (self.xlib.XFlush)(self.display);
        }
    }

    pub fn raise(&mut self) {
        unsafe {
            (self.xlib.XRaiseWindow)(self.display, self.window);
            (self.xlib.XFlush)(self.display);
        }
    }

    /// Copy packed `0x00RRGGBB` pixels into the overlay. The image points at
    /// a temporary buffer, so it is detached before `XDestroyImage` (which
    /// would otherwise free Rust-owned memory).
    pub fn present(&mut self, pixels: &[u32], width: u32, height: u32) -> Result<(), String> {
        if pixels.len() < width as usize * height as usize || width == 0 || height == 0 {
            return Err("overlay image has the wrong size".into());
        }
        let screen = unsafe { (self.xlib.XDefaultScreen)(self.display) };
        let depth = unsafe { (self.xlib.XDefaultDepth)(self.display, screen) };
        let visual = unsafe { (self.xlib.XDefaultVisual)(self.display, screen) };
        let mut data: Vec<u32> = pixels[..width as usize * height as usize].to_vec();
        let image = unsafe {
            (self.xlib.XCreateImage)(
                self.display,
                visual,
                depth as u32,
                ZPixmap,
                0,
                data.as_mut_ptr() as *mut _,
                width,
                height,
                32,
                0,
            )
        };
        if image.is_null() {
            return Err("cannot create XImage".into());
        }
        unsafe {
            (self.xlib.XPutImage)(
                self.display,
                self.window,
                self.gc,
                image,
                0,
                0,
                0,
                0,
                width,
                height,
            );
            (*image).data = std::ptr::null_mut();
            (self.xlib.XDestroyImage)(image);
            (self.xlib.XFlush)(self.display);
        }
        Ok(())
    }

    fn apply_input_shape(&self, window: XWindow) {
        let Some(xf) = self.xfixes.as_ref() else {
            return;
        };
        unsafe {
            let region = (xf.XFixesCreateRegion)(self.display, std::ptr::null_mut(), 0);
            if region != 0 {
                (xf.XFixesSetWindowShapeRegion)(self.display, window, SHAPE_INPUT, 0, 0, region);
                (xf.XFixesDestroyRegion)(self.display, region);
            }
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        unsafe {
            (self.xlib.XFreeGC)(self.display, self.gc);
            (self.xlib.XDestroyWindow)(self.display, self.window);
            (self.xlib.XFlush)(self.display);
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}
