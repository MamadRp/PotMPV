//! On-screen display model: the text and bars PotMPV overlays on the
//! video (position/volume/speed/track info). Kept as data so any renderer
//! — software overlay, GPU shader, or a terminal — can draw it.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct OsdLine {
    pub text: String,
    /// 0..100; used for bars (volume, seek position).
    pub value: Option<f32>,
    /// Show a progress bar under the text.
    pub bar: bool,
}

impl OsdLine {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            value: None,
            bar: false,
        }
    }

    pub fn with_bar(text: impl Into<String>, value: f32) -> Self {
        Self {
            text: text.into(),
            value: Some(value),
            bar: true,
        }
    }
}

impl fmt::Display for OsdLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.text)?;
        if let Some(v) = self.value {
            write!(f, " {v:.0}%")?;
        }
        Ok(())
    }
}

/// Current OSD state: up to a few transient lines plus a persistent
/// status line, mirroring PotMPV's overlay behaviour (lines fade after
/// a timeout; the status bar stays).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Osd {
    pub lines: Vec<OsdLine>,
    pub status: String,
    /// Milliseconds remaining before the transient lines clear.
    pub ttl_ms: u32,
}

impl Osd {
    pub fn new() -> Self {
        Self::default()
    }

    /// Show transient lines for `ttl` milliseconds (replacing any shown).
    pub fn show(&mut self, lines: Vec<OsdLine>, ttl: u32) {
        self.lines = lines;
        self.ttl_ms = ttl;
    }

    /// Convenience: a single transient text line.
    pub fn flash(&mut self, text: impl Into<String>) {
        self.show(vec![OsdLine::text(text)], 1_500);
    }

    /// Update the persistent status bar (position/volume/speed).
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Advance time; clears the transient lines when the TTL expires.
    /// Returns true when the lines were cleared (a redraw is needed).
    pub fn tick(&mut self, elapsed_ms: u32) -> bool {
        if self.lines.is_empty() {
            return false;
        }
        if self.ttl_ms <= elapsed_ms {
            self.lines.clear();
            self.ttl_ms = 0;
            return true;
        }
        self.ttl_ms -= elapsed_ms;
        false
    }

    /// Render everything to a single string (used by the terminal UI and
    /// by tests; a graphical renderer draws the same content).
    pub fn render(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            out.push_str(&l.to_string());
            out.push('\n');
        }
        if !self.status.is_empty() {
            out.push_str(&self.status);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_shows_line_then_expires() {
        let mut osd = Osd::new();
        osd.flash("Volume 50%");
        assert_eq!(osd.lines.len(), 1);
        assert!(osd.render().contains("Volume 50%"));

        assert!(!osd.tick(1_000), "still within the 1.5 s TTL");
        assert_eq!(osd.lines.len(), 1);
        assert!(osd.tick(600), "TTL expired, needs redraw");
        assert!(osd.lines.is_empty());
        assert!(osd.render().is_empty(), "status is empty too");
    }

    #[test]
    fn tick_on_empty_osd_is_a_noop() {
        let mut osd = Osd::new();
        assert!(!osd.tick(100));
    }

    #[test]
    fn status_survives_transient_expiry() {
        let mut osd = Osd::new();
        osd.set_status("00:12 / 02:30");
        osd.flash("Muted");
        osd.tick(5_000);
        assert!(osd.lines.is_empty());
        assert!(osd.render().contains("00:12 / 02:30"));
    }

    #[test]
    fn bar_lines_render_value() {
        let l = OsdLine::with_bar("Volume", 75.0);
        assert_eq!(l.to_string(), "Volume 75%");
    }

    #[test]
    fn show_replaces_previous_lines() {
        let mut osd = Osd::new();
        osd.flash("one");
        osd.flash("two");
        assert_eq!(osd.lines.len(), 1);
        assert_eq!(osd.lines[0].text, "two");
    }
}
