//! pot-gui: everything between the engine and the screen.
//!
//! PotMPV's UI layer is a Win32 window plus a skin engine (`.dsf`
//! layouts, `SimpleMenu.xml` command IDs) and a hotkey table. This crate
//! carries the platform-independent half of that: the key/command mapping,
//! the OSD/status model the renderer draws, and the `FrameSink` contract
//! the engine pushes presented frames into. The concrete window backend is
//! optional (`window` feature, minifb) so the whole stack stays testable
//! headlessly.

pub mod bindings;
pub mod osd;
pub mod sink;

pub use bindings::{key_to_command, resolve_binding, Key};
pub use osd::{Osd, OsdLine};
pub use sink::{FrameSink, HeadlessSink, PresentedFrame};

#[cfg(feature = "window")]
pub mod window;

#[cfg(all(feature = "window", target_os = "linux"))]
pub mod x11;

#[cfg(feature = "window")]
pub use window::{MouseEvent, MouseKind, WindowSink};
