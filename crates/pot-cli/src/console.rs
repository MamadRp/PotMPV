//! Terminal formatting helpers: durations, bitrates, byte sizes and a tiny
//! progress bar (the OSD equivalent for a console player).

use std::io::Write;
use std::time::Duration;

/// `1234567` -> `02:03` / `1:02:03`.
pub fn format_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn format_duration(d: Duration) -> String {
    format_ms(d.as_millis() as u64)
}

/// `128000` -> `128 kb/s`.
pub fn format_bitrate(bps: Option<u64>) -> String {
    match bps {
        Some(b) if b >= 1_000_000 => format!("{:.1} Mb/s", b as f64 / 1_000_000.0),
        Some(b) if b >= 1_000 => format!("{} kb/s", b / 1_000),
        Some(b) => format!("{b} b/s"),
        None => "-".into(),
    }
}

/// `12345678` -> `11.8 MiB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Draw a one-line progress bar: `#####----- 42.0%  00:12/00:28`.
pub fn progress_line(percent: f64, width: usize) -> String {
    let percent = percent.clamp(0.0, 100.0);
    let filled = ((percent / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);
    format!(
        "[{}{}] {:5.1}%",
        "#".repeat(filled),
        "-".repeat(width - filled),
        percent
    )
}

/// Print a progress line in place (carriage return), flushing so it shows
/// up in redirected output too.
pub fn print_progress_in_place(line: &str) {
    let mut out = std::io::stdout();
    let _ = write!(out, "\r{line}");
    let _ = out.flush();
}

pub fn clear_progress_line() {
    let mut out = std::io::stdout();
    let _ = write!(out, "\r{:80}\r", "");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_format_like_potmpv() {
        assert_eq!(format_ms(0), "00:00");
        assert_eq!(format_ms(65_000), "01:05");
        assert_eq!(format_ms(3_725_000), "1:02:05");
    }

    #[test]
    fn bitrates_scale() {
        assert_eq!(format_bitrate(Some(128_000)), "128 kb/s");
        assert_eq!(format_bitrate(Some(4_500_000)), "4.5 Mb/s");
        assert_eq!(format_bitrate(None), "-");
    }

    #[test]
    fn bytes_scale() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(12_345_678), "11.8 MiB");
    }

    #[test]
    fn progress_bar_width_is_exact() {
        let line = progress_line(50.0, 10);
        // "[#####-----] ..." -> 10 bar chars between brackets.
        let inner = line.split('[').nth(1).unwrap().split(']').next().unwrap();
        assert_eq!(inner.len(), 10);
        assert!(line.contains("50.0%"));
        // Clamped above 100.
        let over = progress_line(150.0, 4);
        assert!(over.starts_with("[####]"));
    }
}
