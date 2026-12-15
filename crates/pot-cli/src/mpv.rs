//! Minimal, stable-ABI bindings to libmpv.
//!
//! The Linux build uses libmpv (FFmpeg's libavcodec/libavformat plus a GPU
//! video output) as the playback engine, exactly the decoder family
//! PotMPV's own `ffcodec64.dll` wraps on Windows. libmpv is loaded at
//! runtime because the runtime package ships `libmpv.so.2` without a
//! development symlink; nothing here is linked at build time.

use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::ptr;

use libloading::Library;

type MpvHandle = *mut c_void;

const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;
const FORMAT_NODE: c_int = 6;
// mpv_format values inside mpv_node.
const NODE_DOUBLE: c_int = 5;
const NODE_ARRAY: c_int = 7;
const NODE_MAP: c_int = 8;

/// `mpv_node` layout from the stable client API (union + format).
#[repr(C)]
struct MpvNode {
    u: MpvNodeUnion,
    format: c_int,
}

#[repr(C)]
union MpvNodeUnion {
    string: *mut c_char,
    flag: c_int,
    int64: i64,
    double_: c_double,
    list: *mut MpvNodeList,
    ba: *mut c_void,
}

/// `mpv_node_list` layout: num entries, values, keys (maps only).
#[repr(C)]
struct MpvNodeList {
    num: c_int,
    values: *mut MpvNode,
    keys: *mut *mut c_char,
}

struct Api {
    create: unsafe extern "C" fn() -> MpvHandle,
    initialize: unsafe extern "C" fn(MpvHandle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(MpvHandle),
    set_option_string: unsafe extern "C" fn(MpvHandle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(MpvHandle, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(MpvHandle, *const c_char, c_int, *mut c_void) -> c_int,
    get_property_string: unsafe extern "C" fn(MpvHandle, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    free_node_contents: unsafe extern "C" fn(*mut MpvNode),
    command: unsafe extern "C" fn(MpvHandle, *const *const c_char) -> c_int,
    command_string: unsafe extern "C" fn(MpvHandle, *const c_char) -> c_int,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    wait_event: unsafe extern "C" fn(MpvHandle, c_double) -> *mut MpvEventRaw,
}

/// `mpv_event` layout from the stable client API.
#[repr(C)]
struct MpvEventRaw {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

/// `mpv_event_end_file` prefix (reason + error are stable across versions).
#[repr(C)]
struct MpvEndFileRaw {
    reason: c_int,
    error: c_int,
}

/// `mpv_event_log_message` layout.
#[repr(C)]
struct MpvLogRaw {
    prefix: *const c_char,
    level: *const c_char,
    text: *const c_char,
    log_level: c_int,
}

/// Events the GUI loop cares about; everything else is drained and dropped
/// so the libmpv queue never fills up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MpvEvent {
    StartFile,
    FileLoaded,
    /// Playback of the current file ended. `reason`: 0 EOF, 2 stop,
    /// 3 quit, 4 error, 5 redirect (mpv `MPV_END_FILE_REASON_*`).
    EndFile {
        reason: i32,
        error: String,
    },
    Log(String),
    Shutdown,
}

/// One libmpv instance. The context must stay on the thread that created
/// it; the GUI backend owns it on the playback thread.
pub struct Mpv {
    _lib: Library,
    api: Api,
    ctx: MpvHandle,
}

// The context is confined to one thread, but the struct is moved into the
// playback closure before use, which is safe because no API call happens
// between creation and the move.
unsafe impl Send for Mpv {}

impl Mpv {
    pub fn new() -> Result<Self, String> {
        let mut last = String::new();
        for name in ["libmpv.so.2", "libmpv.so.1", "libmpv.so"] {
            let lib = match unsafe { Library::new(name) } {
                Ok(lib) => lib,
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            macro_rules! sym {
                ($name:literal, $ty:ty) => {
                    match unsafe { lib.get::<$ty>(concat!($name, "\0").as_bytes()) } {
                        Ok(sym) => *sym,
                        Err(e) => return Err(format!("libmpv missing {}: {e}", $name)),
                    }
                };
            }
            let api = Api {
                create: sym!("mpv_create", unsafe extern "C" fn() -> MpvHandle),
                initialize: sym!("mpv_initialize", unsafe extern "C" fn(MpvHandle) -> c_int),
                terminate_destroy: sym!("mpv_terminate_destroy", unsafe extern "C" fn(MpvHandle)),
                set_option_string: sym!(
                    "mpv_set_option_string",
                    unsafe extern "C" fn(MpvHandle, *const c_char, *const c_char) -> c_int
                ),
                set_property_string: sym!(
                    "mpv_set_property_string",
                    unsafe extern "C" fn(MpvHandle, *const c_char, *const c_char) -> c_int
                ),
                get_property: sym!(
                    "mpv_get_property",
                    unsafe extern "C" fn(MpvHandle, *const c_char, c_int, *mut c_void) -> c_int
                ),
                get_property_string: sym!(
                    "mpv_get_property_string",
                    unsafe extern "C" fn(MpvHandle, *const c_char) -> *mut c_char
                ),
                free: sym!("mpv_free", unsafe extern "C" fn(*mut c_void)),
                free_node_contents: sym!(
                    "mpv_free_node_contents",
                    unsafe extern "C" fn(*mut MpvNode)
                ),
                command: sym!(
                    "mpv_command",
                    unsafe extern "C" fn(MpvHandle, *const *const c_char) -> c_int
                ),
                command_string: sym!(
                    "mpv_command_string",
                    unsafe extern "C" fn(MpvHandle, *const c_char) -> c_int
                ),
                error_string: sym!(
                    "mpv_error_string",
                    unsafe extern "C" fn(c_int) -> *const c_char
                ),
                wait_event: sym!(
                    "mpv_wait_event",
                    unsafe extern "C" fn(MpvHandle, c_double) -> *mut MpvEventRaw
                ),
            };
            let ctx = unsafe { (api.create)() };
            if ctx.is_null() {
                return Err("mpv_create returned NULL".into());
            }
            return Ok(Self {
                _lib: lib,
                api,
                ctx,
            });
        }
        Err(format!("libmpv not found: {last}"))
    }

    fn err(&self, code: c_int) -> String {
        if code >= 0 {
            return String::new();
        }
        let ptr = unsafe { (self.api.error_string)(code) };
        if ptr.is_null() {
            return format!("mpv error {code}");
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    fn c_name(name: &str) -> Result<CString, String> {
        CString::new(name).map_err(|_| format!("invalid mpv property name: {name}"))
    }

    /// Set an option before `initialize`.
    pub fn set_option(&mut self, name: &str, value: &str) -> Result<(), String> {
        let n = Self::c_name(name)?;
        let v = CString::new(value.replace('\0', " ")).map_err(|e| e.to_string())?;
        let code = unsafe { (self.api.set_option_string)(self.ctx, n.as_ptr(), v.as_ptr()) };
        if code < 0 {
            return Err(format!("mpv option {name}={value}: {}", self.err(code)));
        }
        Ok(())
    }

    pub fn set_prop(&mut self, name: &str, value: &str) -> Result<(), String> {
        let n = Self::c_name(name)?;
        let v = CString::new(value.replace('\0', " ")).map_err(|e| e.to_string())?;
        let code = unsafe { (self.api.set_property_string)(self.ctx, n.as_ptr(), v.as_ptr()) };
        if code < 0 {
            return Err(format!("mpv property {name}={value}: {}", self.err(code)));
        }
        Ok(())
    }

    pub fn initialize(&mut self) -> Result<(), String> {
        let code = unsafe { (self.api.initialize)(self.ctx) };
        if code < 0 {
            return Err(format!("mpv initialize: {}", self.err(code)));
        }
        Ok(())
    }

    pub fn command(&mut self, args: &[&str]) -> Result<(), String> {
        let mut owned = Vec::with_capacity(args.len());
        for arg in args {
            owned.push(CString::new(*arg).map_err(|e| e.to_string())?);
        }
        let mut pointers: Vec<*const c_char> = owned.iter().map(|s| s.as_ptr()).collect();
        pointers.push(ptr::null());
        let code = unsafe { (self.api.command)(self.ctx, pointers.as_ptr()) };
        if code < 0 {
            return Err(format!("mpv {}: {}", args.join(" "), self.err(code)));
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn command_string(&mut self, line: &str) -> Result<(), String> {
        let line = CString::new(line).map_err(|e| e.to_string())?;
        let code = unsafe { (self.api.command_string)(self.ctx, line.as_ptr()) };
        if code < 0 {
            return Err(format!("mpv {line:?}: {}", self.err(code)));
        }
        Ok(())
    }

    /// Drain pending libmpv events without blocking. This is how load
    /// failures surface: `loadfile` itself succeeds asynchronously, and a
    /// bad file/stream only reports back as an EndFile error event (plus a
    /// log line when `msg-level` allows it).
    pub fn drain_events(&mut self) -> Vec<MpvEvent> {
        let mut out = Vec::new();
        for _ in 0..256 {
            let raw = unsafe { (self.api.wait_event)(self.ctx, 0.0) };
            if raw.is_null() {
                break;
            }
            let event = unsafe { &*raw };
            match event.event_id {
                0 => break, // MPV_EVENT_NONE: queue empty
                1 => out.push(MpvEvent::Shutdown),
                2 => {
                    // MPV_EVENT_LOG_MESSAGE
                    if !event.data.is_null() {
                        let log = unsafe { &*(event.data as *const MpvLogRaw) };
                        if !log.text.is_null() {
                            let text = unsafe { CStr::from_ptr(log.text) }
                                .to_string_lossy()
                                .trim()
                                .to_string();
                            if !text.is_empty() {
                                out.push(MpvEvent::Log(text));
                            }
                        }
                    }
                }
                6 => out.push(MpvEvent::StartFile),
                7 => {
                    // MPV_EVENT_END_FILE
                    let (reason, code) = if event.data.is_null() {
                        (0, event.error)
                    } else {
                        let end = unsafe { &*(event.data as *const MpvEndFileRaw) };
                        (end.reason, end.error)
                    };
                    out.push(MpvEvent::EndFile {
                        reason,
                        error: if code < 0 {
                            self.err(code)
                        } else {
                            String::new()
                        },
                    });
                }
                8 => out.push(MpvEvent::FileLoaded),
                _ => {}
            }
        }
        out
    }

    pub fn get_double(&mut self, name: &str) -> Option<f64> {
        let n = Self::c_name(name).ok()?;
        let mut value: c_double = 0.0;
        let code = unsafe {
            (self.api.get_property)(
                self.ctx,
                n.as_ptr(),
                FORMAT_DOUBLE,
                &mut value as *mut _ as *mut c_void,
            )
        };
        (code >= 0).then_some(value)
    }

    pub fn get_i64(&mut self, name: &str) -> Option<i64> {
        let n = Self::c_name(name).ok()?;
        let mut value: i64 = 0;
        let code = unsafe {
            (self.api.get_property)(
                self.ctx,
                n.as_ptr(),
                FORMAT_INT64,
                &mut value as *mut _ as *mut c_void,
            )
        };
        (code >= 0).then_some(value)
    }

    pub fn get_flag(&mut self, name: &str) -> Option<bool> {
        let n = Self::c_name(name).ok()?;
        let mut value: c_int = 0;
        let code = unsafe {
            (self.api.get_property)(
                self.ctx,
                n.as_ptr(),
                FORMAT_FLAG,
                &mut value as *mut _ as *mut c_void,
            )
        };
        (code >= 0).then_some(value != 0)
    }

    /// Buffered ranges in seconds from `demuxer-cache-state`
    /// (`seekable-ranges`: list of {start, end} maps). The property is a
    /// node, not a string — get_property_string only yields the
    /// placeholder "cache-state" — so read it with FORMAT_NODE.
    pub fn cache_ranges(&mut self) -> Vec<(f64, f64)> {
        let Ok(name) = Self::c_name("demuxer-cache-state") else {
            return Vec::new();
        };
        let mut node = MpvNode {
            u: MpvNodeUnion { int64: 0 },
            format: 0,
        };
        let code = unsafe {
            (self.api.get_property)(
                self.ctx,
                name.as_ptr(),
                FORMAT_NODE,
                &mut node as *mut _ as *mut c_void,
            )
        };
        if code < 0 {
            return Vec::new();
        }
        let ranges = unsafe { parse_seekable_ranges(&node) };
        unsafe { (self.api.free_node_contents)(&mut node) };
        ranges
    }

    /// Full demuxer cache state: seekable ranges, cache end (seconds)
    /// and on-disk cache bytes. `file-cache-bytes` covers every
    /// demuxer (separate YouTube audio+video), unlike `cache-speed`
    /// which only reports the main demuxer and understates the rate.
    pub fn cache_state(&mut self) -> (Vec<(f64, f64)>, Option<f64>, Option<i64>) {
        let Ok(name) = Self::c_name("demuxer-cache-state") else {
            return (Vec::new(), None, None);
        };
        let mut node = MpvNode {
            u: MpvNodeUnion { int64: 0 },
            format: 0,
        };
        let code = unsafe {
            (self.api.get_property)(
                self.ctx,
                name.as_ptr(),
                FORMAT_NODE,
                &mut node as *mut _ as *mut c_void,
            )
        };
        if code < 0 {
            return (Vec::new(), None, None);
        }
        let out = unsafe {
            (
                parse_seekable_ranges(&node),
                node_map_double(&node, "cache-end"),
                node_map_i64(&node, "file-cache-bytes"),
            )
        };
        unsafe { (self.api.free_node_contents)(&mut node) };
        out
    }

    pub fn get_string(&mut self, name: &str) -> Option<String> {
        let n = Self::c_name(name).ok()?;
        let ptr = unsafe { (self.api.get_property_string)(self.ctx, n.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        let value = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.api.free)(ptr as *mut c_void) };
        Some(value)
    }
}

/// Read a numeric field from an mpv node map.
///
/// # Safety
/// `node` must be a live mpv_node filled by mpv_get_property.
unsafe fn node_map_double(node: &MpvNode, key: &str) -> Option<f64> {
    if node.format != NODE_MAP {
        return None;
    }
    let list = unsafe { node.u.list.as_ref()? };
    if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
        return None;
    }
    for i in 0..list.num as isize {
        let k = unsafe { *list.keys.offset(i) };
        if !k.is_null() && unsafe { CStr::from_ptr(k) }.to_bytes() == key.as_bytes() {
            let v = unsafe { list.values.offset(i).as_ref()? };
            return if v.format == NODE_DOUBLE {
                Some(unsafe { v.u.double_ })
            } else if v.format == FORMAT_INT64 {
                Some(unsafe { v.u.int64 } as f64)
            } else {
                None
            };
        }
    }
    None
}

/// # Safety
/// `node` must be a live mpv_node filled by mpv_get_property.
unsafe fn node_map_i64(node: &MpvNode, key: &str) -> Option<i64> {
    unsafe { node_map_double(node, key) }.map(|v| v as i64)
}

/// Walk a `demuxer-cache-state` node: map -> "seekable-ranges" array of
/// {start, end} double maps. Defensive against every shape mismatch —
/// a wrong guess here is a crash in the GUI loop, so bail to empty.
///
/// # Safety
/// `node` must be a live mpv_node filled by mpv_get_property.
unsafe fn parse_seekable_ranges(node: &MpvNode) -> Vec<(f64, f64)> {
    unsafe fn map_get<'a>(node: &'a MpvNode, key: &str) -> Option<&'a MpvNode> {
        if node.format != NODE_MAP {
            return None;
        }
        let list = unsafe { node.u.list.as_ref()? };
        if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
            return None;
        }
        for i in 0..list.num as isize {
            let k = unsafe { *list.keys.offset(i) };
            if k.is_null() {
                continue;
            }
            if unsafe { CStr::from_ptr(k) }.to_bytes() == key.as_bytes() {
                return unsafe { list.values.offset(i).as_ref() };
            }
        }
        None
    }
    unsafe fn as_double(node: &MpvNode) -> Option<f64> {
        if node.format == NODE_DOUBLE {
            Some(unsafe { node.u.double_ })
        } else if node.format == FORMAT_INT64 {
            Some(unsafe { node.u.int64 } as f64)
        } else {
            None
        }
    }
    let Some(ranges) = (unsafe { map_get(node, "seekable-ranges") }) else {
        return Vec::new();
    };
    if ranges.format != NODE_ARRAY {
        return Vec::new();
    }
    let Some(list) = (unsafe { ranges.u.list.as_ref() }) else {
        return Vec::new();
    };
    if list.num <= 0 || list.values.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..list.num as isize {
        let Some(entry) = (unsafe { list.values.offset(i).as_ref() }) else {
            continue;
        };
        let start = unsafe { map_get(entry, "start") }.and_then(|n| unsafe { as_double(n) });
        let end = unsafe { map_get(entry, "end") }.and_then(|n| unsafe { as_double(n) });
        if let (Some(start), Some(end)) = (start, end) {
            // YouTube/ytdl ranges start slightly negative (-0.0065);
            // clamp instead of dropping, or the bar never fills.
            if end > start.max(0.0) {
                out.push((start.max(0.0), end));
            }
        }
    }
    out
}

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { (self.api.terminate_destroy)(self.ctx) };
    }
}
