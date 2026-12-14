//! Frame presentation: the contract between the renderer and whatever
//! shows the picture (a window, a recorder, or a test harness).

/// A frame handed to the sink, already converted to a displayable layout.
#[derive(Debug, Clone, PartialEq)]
pub struct PresentedFrame {
    /// Width in pixels of `pixels`.
    pub width: u32,
    pub height: u32,
    /// Packed RGB (or XRGB) pixels, `width * height` entries.
    pub pixels: Vec<u32>,
    /// Media timestamp in milliseconds — lets a sink measure A/V drift.
    pub pts_ms: u64,
    /// Sequence number since the last seek (increments per presented frame).
    pub seq: u64,
}

impl PresentedFrame {
    /// Encode one RGB triple into the packed pixel format used by the
    /// sinks (0x00RRGGBB, matching minifb's expectations).
    pub fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
        ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    /// Build a solid-colour frame — handy for tests and for the "no signal"
    /// placeholder while a stream is loading.
    pub fn solid(width: u32, height: u32, rgb: (u8, u8, u8), pts_ms: u64, seq: u64) -> Self {
        let px = Self::pack_rgb(rgb.0, rgb.1, rgb.2);
        Self {
            width,
            height,
            pixels: vec![px; (width * height) as usize],
            pts_ms,
            seq,
        }
    }
}

/// Something that can display frames.
pub trait FrameSink {
    /// Present a frame; returns false when the sink rejected it (window
    /// closed, buffer mismatch the sink chose not to rescale). Ownership is
    /// transferred so a window sink can hand the pixels to its render
    /// thread without copying them.
    fn present(&mut self, frame: PresentedFrame) -> bool;
    /// Resize the output surface (window resized by the user).
    fn resize(&mut self, _width: u32, _height: u32) {}
    /// Block until the sink is ready for another frame (vsync pacing),
    /// returning false when it should stop.
    fn wait_ready(&mut self) -> bool {
        true
    }
    /// True while the sink still wants frames (window open).
    fn is_open(&self) -> bool {
        true
    }
}

/// Sink that keeps only the most recent frame — used headlessly and in
/// tests to assert what would have been shown.
#[derive(Debug, Default)]
pub struct HeadlessSink {
    pub last: Option<PresentedFrame>,
    pub presented: u64,
    pub rejected: u64,
    /// When set, reject frames whose pixel count differs (simulates a sink
    /// that refuses a size change until `resize` is called).
    strict_size: Option<(u32, u32)>,
}

impl HeadlessSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn strict_about_size(width: u32, height: u32) -> Self {
        Self {
            strict_size: Some((width, height)),
            ..Self::default()
        }
    }

    /// The most recent frame's pixels, if any.
    pub fn last_pixels(&self) -> Option<&[u32]> {
        self.last.as_ref().map(|f| f.pixels.as_slice())
    }
}

impl FrameSink for HeadlessSink {
    fn present(&mut self, frame: PresentedFrame) -> bool {
        if let Some((w, h)) = self.strict_size {
            if (frame.width, frame.height) != (w, h) {
                self.rejected += 1;
                return false;
            }
        }
        self.presented += 1;
        self.last = Some(frame);
        true
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.strict_size = Some((width, height));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_rgb_matches_0xrrggbb() {
        assert_eq!(PresentedFrame::pack_rgb(0x12, 0x34, 0x56), 0x123456);
        assert_eq!(PresentedFrame::pack_rgb(0, 0, 0), 0);
    }

    #[test]
    fn solid_frame_has_expected_pixel_count() {
        let f = PresentedFrame::solid(4, 3, (10, 20, 30), 1_000, 7);
        assert_eq!(f.pixels.len(), 12);
        assert!(f
            .pixels
            .iter()
            .all(|&p| p == PresentedFrame::pack_rgb(10, 20, 30)));
        assert_eq!(f.pts_ms, 1_000);
        assert_eq!(f.seq, 7);
    }

    #[test]
    fn headless_sink_keeps_last_frame() {
        let mut s = HeadlessSink::new();
        assert!(s.present(PresentedFrame::solid(2, 2, (1, 2, 3), 0, 0)));
        assert!(s.present(PresentedFrame::solid(2, 2, (4, 5, 6), 40, 1)));
        assert_eq!(s.presented, 2);
        let last = s.last.as_ref().unwrap();
        assert_eq!(last.seq, 1);
        assert_eq!(last.pixels[0], PresentedFrame::pack_rgb(4, 5, 6));
        assert!(s.last_pixels().is_some());
    }

    #[test]
    fn strict_sink_rejects_mismatched_size_until_resized() {
        let mut s = HeadlessSink::strict_about_size(640, 480);
        assert!(!s.present(PresentedFrame::solid(320, 240, (0, 0, 0), 0, 0)));
        assert_eq!(s.rejected, 1);
        assert_eq!(s.presented, 0);

        s.resize(320, 240);
        assert!(s.present(PresentedFrame::solid(320, 240, (0, 0, 0), 0, 1)));
        assert_eq!(s.presented, 1);
    }

    #[test]
    fn default_sink_accepts_everything() {
        let mut s = HeadlessSink::new();
        for i in 0..5 {
            assert!(s.present(PresentedFrame::solid(8, 8, (0, 0, 0), i * 40, i)));
        }
        assert_eq!(s.presented, 5);
        assert_eq!(s.rejected, 0);
        assert!(s.is_open());
        assert!(s.wait_ready());
    }
}
