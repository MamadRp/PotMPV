//! Parse `ffmpeg -progress pipe:2` key=value output into structured
//! progress, so a convert dialog can show percent and ETA like PotMPV's.

use std::time::Duration;

/// One decoded progress snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Progress {
    /// Output time in microseconds (`out_time_us`).
    pub out_time_us: Option<u64>,
    /// Frames encoded so far (`frame=N`).
    pub frame: Option<u64>,
    /// Frames per second measured by ffmpeg (`fps=N`).
    pub fps: Option<f64>,
    /// Target size in kilobytes (`total_size`).
    pub total_size_kb: Option<u64>,
    /// Bitrate in kbits/s (`bitrate`).
    pub bitrate_kbps: Option<f64>,
    /// True once `progress=end` arrives.
    pub done: bool,
}

impl Progress {
    pub fn out_time(&self) -> Option<Duration> {
        self.out_time_us.map(Duration::from_micros)
    }

    /// Percentage of a known total duration (0..100), or `None`.
    pub fn percent_of(&self, total: Duration) -> Option<f64> {
        let out = self.out_time()?;
        if total.as_secs_f64() <= 0.0 {
            return None;
        }
        Some((out.as_secs_f64() / total.as_secs_f64() * 100.0).clamp(0.0, 100.0))
    }

    /// Estimated time remaining for a known total duration.
    ///
    /// Derived purely from position vs total: `fps` is a *measured* rate that
    /// ffmpeg only reports while encoding, and requiring it here would make
    /// ETA disappear on the first progress block. (A smoothed ETA can layer
    /// `fps` on top later without changing this signature.)
    pub fn eta(&self, total: Duration) -> Option<Duration> {
        let out = self.out_time()?;
        if out >= total {
            return Some(Duration::ZERO);
        }
        Some(total - out)
    }
}

/// Incremental parser: feed lines, get the latest snapshot.
#[derive(Debug, Default, Clone)]
pub struct ProgressParser {
    current: Progress,
}

impl ProgressParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one line of ffmpeg progress output. Returns `true` when this
    /// line completed a snapshot (`progress=end` or a time update).
    pub fn push_line(&mut self, line: &str) -> bool {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        let value = value.trim();
        match key.trim() {
            "out_time_us" | "out_time_ms" => {
                // ffmpeg emits microseconds under both keys (a long-standing
                // quirk: out_time_ms is also microseconds).
                if let Ok(v) = value.parse::<u64>() {
                    self.current.out_time_us = Some(v);
                    return true;
                }
            }
            "out_time" => {
                // "HH:MM:SS.microseconds"
                if let Some(us) = parse_out_time(value) {
                    self.current.out_time_us = Some(us);
                    return true;
                }
            }
            "frame" => {
                if let Ok(v) = value.parse::<u64>() {
                    self.current.frame = Some(v);
                }
            }
            "fps" => {
                if let Ok(v) = value.parse::<f64>() {
                    self.current.fps = Some(v);
                }
            }
            "total_size" => {
                if let Ok(v) = value.parse::<u64>() {
                    self.current.total_size_kb = Some(v / 1024);
                }
            }
            "bitrate" => {
                let cleaned = value.trim_end_matches("kbits/s").trim();
                if let Ok(v) = cleaned.parse::<f64>() {
                    self.current.bitrate_kbps = Some(v);
                }
            }
            "progress" => {
                if value == "end" {
                    self.current.done = true;
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    /// Latest snapshot.
    pub fn progress(&self) -> &Progress {
        &self.current
    }

    pub fn into_progress(self) -> Progress {
        self.current
    }

    /// Reset for a new job.
    pub fn reset(&mut self) {
        self.current = Progress::default();
    }
}

/// Feed one line into `parser`; returns true when the line updated the
/// snapshot. Free-function form so callers (the CLI's reader loop) can pass
/// it straight to a parser held in a local variable.
pub fn parse_progress_line(line: &str, parser: &mut ProgressParser) -> bool {
    parser.push_line(line)
}

fn parse_out_time(s: &str) -> Option<u64> {
    // HH:MM:SS.ffffff
    let mut parts = s.split(':');
    let h: u64 = parts.next()?.trim().parse().ok()?;
    let m: u64 = parts.next()?.trim().parse().ok()?;
    let rest = parts.next()?.trim();
    let (sec, frac) = match rest.split_once('.') {
        Some((a, b)) => (a, b),
        None => (rest, "0"),
    };
    let sec: u64 = sec.parse().ok()?;
    let frac = frac.trim_end_matches('u'); // tolerate "123456us"
    let micros: u64 = if frac.is_empty() {
        0
    } else {
        // Normalise to 6 digits.
        let mut f = frac.to_string();
        while f.len() < 6 {
            f.push('0');
        }
        f[..6].parse().ok()?
    };
    Some(((h * 3600 + m * 60 + sec) * 1_000_000) + micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_progress_block() {
        let mut p = ProgressParser::new();
        let lines = [
            "frame=120",
            "fps=60.0",
            "bitrate=1234.5kbits/s",
            "total_size=1048576",
            "out_time_us=2000000",
            "progress=continue",
        ];
        for l in lines {
            p.push_line(l);
        }
        let prog = p.progress();
        assert_eq!(prog.frame, Some(120));
        assert_eq!(prog.fps, Some(60.0));
        assert_eq!(prog.bitrate_kbps, Some(1234.5));
        assert_eq!(prog.total_size_kb, Some(1024));
        assert_eq!(prog.out_time_us, Some(2_000_000));
        assert!(!prog.done);
    }

    #[test]
    fn end_marker_sets_done() {
        let mut p = ProgressParser::new();
        p.push_line("out_time_us=1000");
        assert!(p.push_line("progress=end"));
        assert!(p.progress().done);
    }

    #[test]
    fn parses_hh_mm_ss_out_time() {
        let mut p = ProgressParser::new();
        p.push_line("out_time=00:01:30.500000");
        assert_eq!(p.progress().out_time_us, Some(90_500_000));
    }

    #[test]
    fn percent_and_eta_against_total() {
        let mut p = ProgressParser::new();
        p.push_line("out_time_us=5000000");
        let total = Duration::from_secs(10);
        let prog = p.progress();
        assert!((prog.percent_of(total).unwrap() - 50.0).abs() < 0.01);
        assert_eq!(prog.eta(total), Some(Duration::from_secs(5)));
        // Past the end: clamped to 100% with a zero ETA.
        p.push_line("out_time_us=12000000");
        let over = p.progress();
        assert!((over.percent_of(total).unwrap() - 100.0).abs() < 0.01);
        assert_eq!(over.eta(total), Some(Duration::ZERO));
    }

    #[test]
    fn garbage_lines_are_ignored() {
        let mut p = ProgressParser::new();
        assert!(!p.push_line(""));
        assert!(!p.push_line("no equals sign here"));
        assert!(!p.push_line("unknown_key=42"));
        assert_eq!(p.progress().frame, None);
    }

    #[test]
    fn reset_clears_snapshot() {
        let mut p = ProgressParser::new();
        p.push_line("frame=9");
        p.reset();
        assert_eq!(p.progress().frame, None);
    }
}
