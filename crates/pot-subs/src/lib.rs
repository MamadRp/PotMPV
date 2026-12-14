//! libass subtitle rendering for the player.
//!
//! PotMPV uses libass for ASS/SSA and converts simpler formats (SRT/VTT)
//! through it as well. We load `libass.so` dynamically so the player still
//! starts on systems without the library (subtitles are then reported as
//! unavailable instead of preventing playback), and blend the rendered
//! glyph bitmaps onto the composed RGB frame on the CPU. The overlay is
//! driven by the master clock, so seeking stays in sync without restarting
//! any subtitle decoder.

use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct AssLibrary {
    _private: [u8; 0],
}
#[repr(C)]
struct AssRenderer {
    _private: [u8; 0],
}
#[repr(C)]
struct AssTrack {
    _private: [u8; 0],
}

#[repr(C)]
struct AssImage {
    w: c_int,
    h: c_int,
    stride: c_int,
    bitmap: *mut u8,
    color: u32,
    dst_x: c_int,
    dst_y: c_int,
    next: *mut AssImage,
}

type FnLibraryInit = unsafe extern "C" fn() -> *mut AssLibrary;
type FnLibraryDone = unsafe extern "C" fn(*mut AssLibrary);
type FnRendererInit = unsafe extern "C" fn(*mut AssLibrary) -> *mut AssRenderer;
type FnRendererDone = unsafe extern "C" fn(*mut AssRenderer);
type FnSetFrameSize = unsafe extern "C" fn(*mut AssRenderer, c_int, c_int);
type FnSetStorageSize = unsafe extern "C" fn(*mut AssRenderer, c_int, c_int);
type FnSetMargins = unsafe extern "C" fn(*mut AssRenderer, c_int, c_int, c_int, c_int);
type FnSetUseMargins = unsafe extern "C" fn(*mut AssRenderer, c_int);
type FnSetPixelAspect = unsafe extern "C" fn(*mut AssRenderer, f64);
type FnSetFontScale = unsafe extern "C" fn(*mut AssRenderer, f64);
type FnSetFonts = unsafe extern "C" fn(
    *mut AssRenderer,
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    c_int,
);
type FnReadFile =
    unsafe extern "C" fn(*mut AssLibrary, *const c_char, *const c_char) -> *mut AssTrack;
type FnFreeTrack = unsafe extern "C" fn(*mut AssTrack);
type FnRenderFrame =
    unsafe extern "C" fn(*mut AssRenderer, *mut AssTrack, i64, *mut c_int) -> *mut AssImage;

struct Api {
    _lib: libloading::Library,
    library_init: FnLibraryInit,
    library_done: FnLibraryDone,
    renderer_init: FnRendererInit,
    renderer_done: FnRendererDone,
    set_frame_size: FnSetFrameSize,
    set_storage_size: Option<FnSetStorageSize>,
    set_margins: FnSetMargins,
    set_use_margins: FnSetUseMargins,
    set_pixel_aspect: FnSetPixelAspect,
    set_font_scale: Option<FnSetFontScale>,
    set_fonts: Option<FnSetFonts>,
    read_file: FnReadFile,
    free_track: FnFreeTrack,
    render_frame: FnRenderFrame,
}

impl Api {
    fn load() -> Result<Self, String> {
        // Prefer the versioned soname; fall back to the unversioned one used
        // by development packages.
        let mut last_error = String::new();
        for name in ["libass.so.9", "libass.so"] {
            // Safety: libass is a normal C library with a stable ABI.
            let lib = match unsafe { libloading::Library::new(name) } {
                Ok(l) => l,
                Err(e) => {
                    last_error = e.to_string();
                    continue;
                }
            };
            unsafe {
                macro_rules! sym {
                    ($name:literal, $ty:ty) => {
                        match lib.get::<$ty>(concat!($name, "\0").as_bytes()) {
                            Ok(s) => *s,
                            Err(e) => return Err(format!("libass missing symbol {}: {e}", $name)),
                        }
                    };
                }
                let library_init = sym!("ass_library_init", FnLibraryInit);
                let library_done = sym!("ass_library_done", FnLibraryDone);
                let renderer_init = sym!("ass_renderer_init", FnRendererInit);
                let renderer_done = sym!("ass_renderer_done", FnRendererDone);
                let set_frame_size = sym!("ass_set_frame_size", FnSetFrameSize);
                let set_storage_size = lib
                    .get::<FnSetStorageSize>(b"ass_set_storage_size\0")
                    .ok()
                    .map(|s| *s);
                let set_margins = sym!("ass_set_margins", FnSetMargins);
                let set_use_margins = sym!("ass_set_use_margins", FnSetUseMargins);
                let set_pixel_aspect = sym!("ass_set_pixel_aspect", FnSetPixelAspect);
                let set_font_scale = lib
                    .get::<FnSetFontScale>(b"ass_set_font_scale\0")
                    .ok()
                    .map(|s| *s);
                let set_fonts = lib.get::<FnSetFonts>(b"ass_set_fonts\0").ok().map(|s| *s);
                let read_file = sym!("ass_read_file", FnReadFile);
                let free_track = sym!("ass_free_track", FnFreeTrack);
                let render_frame = sym!("ass_render_frame", FnRenderFrame);
                return Ok(Self {
                    _lib: lib,
                    library_init,
                    library_done,
                    renderer_init,
                    renderer_done,
                    set_frame_size,
                    set_storage_size,
                    set_margins,
                    set_use_margins,
                    set_pixel_aspect,
                    set_font_scale,
                    set_fonts,
                    read_file,
                    free_track,
                    render_frame,
                });
            }
        }
        Err(format!(
            "libass not found ({last_error}); install libass9 / libass-dev"
        ))
    }
}

/// One glyph run copied out of libass so it can be re-blended without
/// asking libass to lay out the whole frame again.
struct CachedImage {
    w: usize,
    h: usize,
    stride: usize,
    x: i32,
    y: i32,
    bitmap: Vec<u8>,
    rgba: (u8, u8, u8, u8),
}

struct Renderer {
    api: Api,
    library: *mut AssLibrary,
    renderer: *mut AssRenderer,
    track: *mut AssTrack,
    width: i32,
    height: i32,
    font_scale: f64,
    /// Bottom margin as a fraction of the video height (0 = ASS default).
    bottom_ratio: f64,
    /// Last rendered overlay. Subtitles change far less often than the
    /// picture does; caching by 40 ms buckets cuts libass layout work by
    /// roughly half at 60 fps without a visible delay.
    cache: Vec<CachedImage>,
    cache_bucket: i64,
}

impl Renderer {
    fn new(path: &Path, width: u32, height: u32) -> Result<Self, String> {
        let api = Api::load()?;
        let library = unsafe { (api.library_init)() };
        if library.is_null() {
            return Err("libass: ass_library_init failed".into());
        }
        let renderer = unsafe { (api.renderer_init)(library) };
        if renderer.is_null() {
            unsafe { (api.library_done)(library) };
            return Err("libass: ass_renderer_init failed".into());
        }
        if let Some(set_fonts) = api.set_fonts {
            let font = CString::new("sans-serif").unwrap();
            // 3 = ASS_FONTS_PROVIDERS_AUTODETECT (fontconfig on Linux).
            unsafe {
                set_fonts(
                    renderer,
                    std::ptr::null(),
                    font.as_ptr(),
                    3,
                    std::ptr::null(),
                    1,
                )
            };
        }
        unsafe {
            (api.set_margins)(renderer, 0, 0, 0, 0);
            (api.set_use_margins)(renderer, 0);
            (api.set_pixel_aspect)(renderer, 1.0);
            if let Some(set_storage_size) = api.set_storage_size {
                set_storage_size(renderer, width as i32, height as i32);
            }
            (api.set_frame_size)(renderer, width as i32, height as i32);
        }

        let cpath = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "subtitle path contains a NUL byte".to_string())?;
        let track = unsafe { (api.read_file)(library, cpath.as_ptr(), std::ptr::null()) };
        if track.is_null() {
            unsafe {
                (api.renderer_done)(renderer);
                (api.library_done)(library);
            }
            return Err(format!("libass could not parse {}", path.display()));
        }
        Ok(Self {
            api,
            library,
            renderer,
            track,
            width: width as i32,
            height: height as i32,
            font_scale: 1.0,
            bottom_ratio: 0.0,
            cache: Vec::new(),
            cache_bucket: -1,
        })
    }

    /// PotMPV-style subtitle appearance: font scale and vertical
    /// position (bottom margin as a fraction of the frame height).
    fn set_style(&mut self, font_scale: f64, bottom_ratio: f64) {
        self.font_scale = font_scale.clamp(0.25, 4.0);
        self.bottom_ratio = bottom_ratio.clamp(0.0, 0.5);
        unsafe {
            if let Some(set_font_scale) = self.api.set_font_scale {
                set_font_scale(self.renderer, self.font_scale);
            }
            let bottom = (self.height as f64 * self.bottom_ratio) as c_int;
            (self.api.set_margins)(self.renderer, 0, bottom, 0, 0);
            (self.api.set_use_margins)(self.renderer, if bottom > 0 { 1 } else { 0 });
        }
        self.cache_bucket = -1;
    }

    fn resize(&mut self, width: u32, height: u32) {
        let (w, h) = (width.max(1) as i32, height.max(1) as i32);
        if (w, h) == (self.width, self.height) {
            return;
        }
        self.width = w;
        self.height = h;
        unsafe {
            (self.api.set_frame_size)(self.renderer, w, h);
            if let Some(set_storage_size) = self.api.set_storage_size {
                set_storage_size(self.renderer, w, h);
            }
            let bottom = (h as f64 * self.bottom_ratio) as c_int;
            (self.api.set_margins)(self.renderer, 0, bottom, 0, 0);
            (self.api.set_use_margins)(self.renderer, if bottom > 0 { 1 } else { 0 });
        }
        self.cache_bucket = -1;
    }

    fn blend(&mut self, pixels: &mut [u32], width: usize, height: usize, pts_ms: u64) -> bool {
        // Re-layout at most 25 times per second; between those buckets the
        // cached glyph bitmaps are composited directly. A 40 ms subtitle
        // delay is below the threshold where text changes look late.
        let bucket = (pts_ms / 40) as i64;
        if bucket == self.cache_bucket {
            for img in &self.cache {
                blend_image(pixels, width, height, img);
            }
            return false;
        }
        self.cache_bucket = bucket;

        let mut changed = 0;
        let head = unsafe {
            (self.api.render_frame)(
                self.renderer,
                self.track,
                pts_ms.min(i64::MAX as u64) as i64,
                &mut changed,
            )
        };
        self.cache.clear();
        let mut image = head;
        while !image.is_null() {
            // Safety: libass owns a linked list of images valid until the
            // next render call; we copy the bitmap before returning.
            let img = unsafe { &*image };
            if img.bitmap.is_null() || img.w <= 0 || img.h <= 0 || img.stride < img.w {
                image = img.next;
                continue;
            }
            let (r, g, b, color_alpha) = decode_color(img.color);
            if std::env::var_os("POT_DEBUG_ASS").is_some() {
                eprintln!(
                    "ass image {}x{} at {},{} color={:#010x} rgba=({r},{g},{b},{color_alpha})",
                    img.w, img.h, img.dst_x, img.dst_y, img.color
                );
            }
            let stride = img.stride as usize;
            let w = img.w as usize;
            let h = img.h as usize;
            let mut bitmap = vec![0u8; w * h];
            for row in 0..h {
                let src = unsafe { std::slice::from_raw_parts(img.bitmap.add(row * stride), w) };
                bitmap[row * w..row * w + w].copy_from_slice(src);
            }
            self.cache.push(CachedImage {
                w,
                h,
                stride: w,
                x: img.dst_x,
                y: img.dst_y,
                bitmap,
                rgba: (r, g, b, color_alpha),
            });
            image = img.next;
        }
        for img in &self.cache {
            blend_image(pixels, width, height, img);
        }
        changed != 0
    }
}

fn blend_image(pixels: &mut [u32], width: usize, height: usize, img: &CachedImage) {
    let (r, g, b, color_alpha) = img.rgba;
    for row in 0..img.h {
        let y = img.y as isize + row as isize;
        if y < 0 || y >= height as isize {
            continue;
        }
        let dst_row = y as usize * width;
        let src_row = row * img.stride;
        for col in 0..img.w {
            let x = img.x as isize + col as isize;
            if x < 0 || x >= width as isize {
                continue;
            }
            let coverage = img.bitmap[src_row + col] as u32;
            if coverage == 0 {
                continue;
            }
            let alpha = coverage * color_alpha as u32 / 255;
            if alpha == 0 {
                continue;
            }
            let idx = dst_row + x as usize;
            let base = pixels[idx];
            let br = (base >> 16) & 0xff;
            let bg = (base >> 8) & 0xff;
            let bb = base & 0xff;
            let nr = (r as u32 * alpha + br * (255 - alpha)) / 255;
            let ng = (g as u32 * alpha + bg * (255 - alpha)) / 255;
            let nb = (b as u32 * alpha + bb * (255 - alpha)) / 255;
            pixels[idx] = (nr << 16) | (ng << 8) | nb;
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            if !self.track.is_null() {
                (self.api.free_track)(self.track);
            }
            (self.api.renderer_done)(self.renderer);
            (self.api.library_done)(self.library);
        }
    }
}

/// libass packs ASS_Image.color as 0xRRGGBBAA (verified against libass
/// 0.17: red text renders as 0xFF000000, i.e. R=255, A=0).
fn decode_color(color: u32) -> (u8, u8, u8, u8) {
    let r = ((color >> 24) & 0xff) as u8;
    let g = ((color >> 16) & 0xff) as u8;
    let b = ((color >> 8) & 0xff) as u8;
    let a = (color & 0xff) as u8;
    // ASS alpha 0 means opaque, 255 transparent. ASS_Image's bitmap already
    // carries coverage; invert the style alpha to a 0..255 opacity.
    (r, g, b, 255 - a)
}

/// Loaded subtitles for one media file.
pub struct Subtitles {
    renderer: Option<Renderer>,
    source: Option<PathBuf>,
    /// Temporary ASS produced from SRT/VTT or an embedded track; removed on
    /// drop.
    temp: Option<PathBuf>,
    delay_ms: i64,
}

impl Subtitles {
    /// Load an ASS/SSA file, converting SRT/VTT through ffmpeg first.
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut temp = None;
        let ass_path = match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("ass") | Some("ssa") => path.to_path_buf(),
            Some("srt") | Some("vtt") => {
                let out = temp_path("ass");
                let status = Command::new("ffmpeg")
                    .args(["-v", "error", "-y", "-i"])
                    .arg(path)
                    .args(["-f", "ass"])
                    .arg(&out)
                    .status()
                    .map_err(|e| format!("ffmpeg not available to convert subtitles: {e}"))?;
                if !status.success() || !out.exists() {
                    return Err(format!("cannot convert {} to ASS", path.display()));
                }
                temp = Some(out.clone());
                out
            }
            _ => return Err(format!("unsupported subtitle format: {}", path.display())),
        };
        let renderer = Renderer::new(&ass_path, 640, 360)?;
        Ok(Self {
            renderer: Some(renderer),
            source: Some(path.to_path_buf()),
            temp,
            delay_ms: 0,
        })
    }

    /// Load a temporary ASS produced by [`extract_embedded`]; the file is
    /// removed when the subtitles are dropped.
    pub fn load_extracted(path: &Path) -> Result<Self, String> {
        let mut subs = Self::load(path)?;
        subs.temp = Some(path.to_path_buf());
        Ok(subs)
    }

    /// Load an empty placeholder (subtitles disabled).
    pub fn empty() -> Self {
        Self {
            renderer: None,
            source: None,
            temp: None,
            delay_ms: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.renderer.is_none()
    }

    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    pub fn set_delay_ms(&mut self, delay: i64) {
        self.delay_ms = delay;
    }

    /// Set font scale (1.0 = authored size) and bottom margin ratio
    /// (0.0 = default position, 0.5 = halfway up the picture).
    pub fn set_style(&mut self, font_scale: f64, bottom_ratio: f64) {
        if let Some(r) = self.renderer.as_mut() {
            r.set_style(font_scale, bottom_ratio);
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(r) = self.renderer.as_mut() {
            r.resize(width, height);
        }
    }

    /// Blend the subtitle frame for `pts_ms` onto packed 0x00RRGGBB pixels.
    /// Returns true when libass reported a change.
    pub fn blend(&mut self, pixels: &mut [u32], width: usize, height: usize, pts_ms: u64) -> bool {
        let Some(r) = self.renderer.as_mut() else {
            return false;
        };
        if pixels.len() < width * height {
            return false;
        }
        let at = (pts_ms as i64 + self.delay_ms).max(0) as u64;
        r.blend(pixels, width, height, at)
    }
}

impl Drop for Subtitles {
    fn drop(&mut self) {
        if let Some(path) = self.temp.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Find every subtitle file belonging to the media, in preference order.
///
/// Matches `movie.srt`, language variants such as `movie.en.srt` /
/// `movie_fa.ass`, and the `Subs`/`Subtitles` subdirectories. This is what
/// lets `C` cycle sidecars at runtime, like PotMPV's subtitle list.
pub fn find_sidecars(media: &Path) -> Vec<PathBuf> {
    let Some(stem) = media.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return Vec::new();
    };
    // A bare relative filename has an empty parent; scan the current
    // directory in that case, matching the old `find_sidecar` behaviour.
    let dir = media
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut out: Vec<PathBuf> = Vec::new();
    let prefix_dot = format!("{stem}.");
    let prefix_us = format!("{stem}_");
    for base in [
        dir.to_path_buf(),
        dir.join("Subs"),
        dir.join("subs"),
        dir.join("Subtitles"),
    ] {
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if !matches!(ext.as_deref(), Some("ass" | "ssa" | "srt" | "vtt")) {
                continue;
            }
            let Some(file_stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            if file_stem == stem
                || file_stem.starts_with(&prefix_dot)
                || file_stem.starts_with(&prefix_us)
            {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    // Exact `movie.srt` first, then language variants alphabetically.
    out.sort_by_key(|p| {
        let exact = p
            .file_stem()
            .map(|s| s.to_string_lossy() == stem)
            .unwrap_or(false);
        (!exact, p.file_name().map(|s| s.to_owned()))
    });
    out
}

/// Find the preferred subtitle file next to the media.
pub fn find_sidecar(media: &Path) -> Option<PathBuf> {
    find_sidecars(media).into_iter().next()
}

/// Extract an embedded subtitle stream to a temporary ASS file. Bitmap
/// subtitle formats (PGS/DVD) cannot be rendered by libass and return a
/// clear error instead of producing garbage.
pub fn extract_embedded(media: &Path, index: usize) -> Result<PathBuf, String> {
    let out = temp_path("ass");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(media)
        .args(["-map", &format!("0:s:{index}"), "-c:s", "ass", "-f", "ass"])
        .arg(&out)
        .status()
        .map_err(|e| format!("ffmpeg not available to extract subtitles: {e}"))?;
    if !status.success() || !out.exists() {
        let _ = std::fs::remove_file(&out);
        return Err(format!(
            "subtitle track {index} cannot be converted to ASS (bitmap subtitles are unsupported)"
        ));
    }
    Ok(out)
}

fn temp_path(ext: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("pot-sub-{}-{n}.{ext}", std::process::id()))
}

// Keep c_void referenced so the module compiles on targets where libass
// types are opaque without extra imports.
#[allow(dead_code)]
fn _opaque(_: *mut c_void) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_is_found_next_to_media() {
        let dir = std::env::temp_dir().join(format!("pot-sub-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let media = dir.join("movie.mkv");
        let sub = dir.join("movie.srt");
        std::fs::write(&media, b"").unwrap();
        std::fs::write(&sub, b"1\n00:00:00,000 --> 00:00:01,000\nhi\n").unwrap();
        let fa = dir.join("movie.fa.srt");
        std::fs::write(&fa, b"1\n00:00:00,000 --> 00:00:01,000\nsalam\n").unwrap();
        assert_eq!(find_sidecar(&media), Some(sub.clone()));
        let all = find_sidecars(&media);
        assert_eq!(all.first(), Some(&sub));
        assert!(all.contains(&fa));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_red_ass_text_when_libass_is_available() {
        let dir = std::env::temp_dir().join(format!("pot-ass-probe-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("probe.ass");
        let ass = "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 240\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,DejaVu Sans,48,&H000000FF&,&H000000FF&,&H00000000&,&H00000000&,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,TEST\n";
        std::fs::write(&path, ass).unwrap();
        let mut r = match Renderer::new(&path, 320, 240) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("libass unavailable, skipping: {e}");
                return;
            }
        };
        let mut px = vec![0x00FFFFFFu32; 320 * 240];
        let changed = r.blend(&mut px, 320, 240, 1000);
        let reds = px
            .iter()
            .filter(|p| ((**p >> 16) & 0xff) > 150 && ((**p >> 8) & 0xff) < 120)
            .count();
        eprintln!("changed={changed} red_pixels={reds}");
        assert!(reds > 50, "expected red glyph pixels, got {reds}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ass_color_is_decoded_to_rgb() {
        // 0xRRGGBBAA: opaque red is 0xFF000000.
        assert_eq!(decode_color(0xFF000000), (255, 0, 0, 255));
        assert_eq!(decode_color(0x00FF0000), (0, 255, 0, 255));
    }
}
