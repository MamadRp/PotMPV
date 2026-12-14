//! FFmpeg backend via the installed `ffmpeg`/`ffprobe` binaries.
//!
//! This is the Linux-port equivalent of PotMPV's ffcodec64.dll stack:
//! full container/codec coverage (H.264/HEVC/AV1/VP9, AAC/OPUS/DTS/TrueHD,
//! MKV/MP4/TS/FLAC...), hardware decode (`-hwaccel vaapi|cuda|qsv|d3d11va`)
//! and the same encoder families (libx264/x265, nvenc, amf, qsv, libvpx,
//! svt-av1, libopus, aac) through one process boundary instead of a DLL.
//!
//! Using the binaries rather than linking libav* keeps the default build
//! free of system dev packages while giving identical codec reach; the
//! `pot-encode` crate reuses the same bridge for transcoding.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use crate::error::MediaError;
use crate::info::{AudioTrack, MediaInfo, SubtitleTrack, VideoTrack};
use crate::source::{AudioBlock, AudioSource, FrameData, VideoFrame, VideoSource};

fn run_to_string(cmd: &mut Command) -> Result<String, MediaError> {
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| MediaError::Io(e))?;
    if !out.status.success() {
        return Err(MediaError::Probe(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    String::from_utf8(out.stdout).map_err(|e| MediaError::Probe(e.to_string()))
}

fn rate_of(fps: &str) -> Option<f64> {
    // avg_frame_rate looks like "30000/1001" or "25/1".
    let (n, d) = fps.split_once('/')?;
    let n: f64 = n.parse().ok()?;
    let d: f64 = d.parse().ok()?;
    (d > 0.0 && n > 0.0).then(|| n / d)
}

/// Build an ffmpeg `atempo` filter chain for a playback rate. The filter only
/// accepts 0.5..=2.0 per stage, so rates outside that range are reached by
/// chaining stages (`0.25` -> `atempo=0.5,atempo=0.5`). Returns `None` for
/// 1x so the normal command stays filter-free.
pub fn atempo_filter(speed: f64) -> Option<String> {
    if (speed - 1.0).abs() < 1e-3 {
        return None;
    }
    let mut remaining = speed.clamp(0.25, 4.0);
    let mut stages = Vec::new();
    while remaining > 2.0 + 1e-9 {
        stages.push("atempo=2".to_string());
        remaining /= 2.0;
    }
    while remaining < 0.5 - 1e-9 {
        stages.push("atempo=0.5".to_string());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 1e-3 {
        // Keep exact powers clean (`atempo=2`, not `atempo=2.000000`).
        if (remaining - 2.0).abs() < 1e-9 {
            stages.push("atempo=2".to_string());
        } else if (remaining - 0.5).abs() < 1e-9 {
            stages.push("atempo=0.5".to_string());
        } else {
            stages.push(format!("atempo={remaining:.6}"));
        }
    }
    (!stages.is_empty()).then(|| stages.join(","))
}

/// Place `-hwaccel` before `-i` (it is an input option, not an output one).
fn push_hwaccel(cmd: &mut Command, hwaccel: &str) {
    if hwaccel != "none" && hwaccel != "auto" {
        cmd.args(["-hwaccel", hwaccel]);
    }
}

/// Probe with `ffprobe -print_format json` (same inventory the original
/// shows via MediaInfo64.dll).
pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    let mut cmd = Command::new("ffprobe");
    cmd.arg("-v")
        .arg("quiet")
        .arg("-print_format")
        .arg("json")
        .arg("-show_format")
        .arg("-show_streams")
        .arg(path);
    let text = run_to_string(&mut cmd)?;
    parse_ffprobe_json(&text, path)
}

fn parse_ffprobe_json(text: &str, path: &Path) -> Result<MediaInfo, MediaError> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| MediaError::Probe(e.to_string()))?;
    let mut info = MediaInfo {
        path: path.display().to_string(),
        ..Default::default()
    };
    if let Some(fmt) = v.get("format") {
        info.container = fmt
            .get("format_name")
            .and_then(|x| x.as_str())
            .unwrap_or("unknown")
            .to_string();
        info.duration_ms = fmt
            .get("duration")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .map(|s| (s * 1000.0).round() as u64);
        if let Some(tags) = fmt.get("tags").and_then(|t| t.as_object()) {
            for (k, val) in tags {
                if let Some(s) = val.as_str() {
                    info.tags.push((k.clone(), s.to_string()));
                }
            }
        }
    }
    if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
        for (i, st) in streams.iter().enumerate() {
            let codec = st
                .get("codec_name")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string();
            let lang = st
                .get("tags")
                .and_then(|t| t.get("language"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let bit_rate = st
                .get("bit_rate")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse::<u64>().ok());
            match st.get("codec_type").and_then(|x| x.as_str()).unwrap_or("") {
                "video" => info.video.push(VideoTrack {
                    index: i,
                    codec,
                    width: st.get("width").and_then(|x| x.as_u64()).map(|x| x as u32),
                    height: st.get("height").and_then(|x| x.as_u64()).map(|x| x as u32),
                    fps: st
                        .get("avg_frame_rate")
                        .and_then(|x| x.as_str())
                        .and_then(rate_of)
                        .or_else(|| {
                            st.get("r_frame_rate")
                                .and_then(|x| x.as_str())
                                .and_then(rate_of)
                        }),
                    bitrate_bps: bit_rate,
                    pix_fmt: st
                        .get("pix_fmt")
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string()),
                    language: lang,
                }),
                "audio" => info.audio.push(AudioTrack {
                    index: i,
                    codec,
                    sample_rate: st
                        .get("sample_rate")
                        .and_then(|x| x.as_str())
                        .and_then(|s| s.parse().ok()),
                    channels: st
                        .get("channels")
                        .and_then(|x| x.as_u64())
                        .map(|x| x as u16),
                    bitrate_bps: bit_rate,
                    language: lang,
                }),
                "subtitle" => info.subtitle.push(SubtitleTrack {
                    index: i,
                    codec,
                    language: lang,
                }),
                _ => {}
            }
        }
    }
    Ok(info)
}

/// Audio source that pipes one decoded stream out of `ffmpeg` as f32le.
pub struct FfmpegAudio {
    child: Child,
    stdout: Option<ChildStdout>,
    info: MediaInfo,
    channels: u16,
    sample_rate: u32,
    /// Bytes consumed so far — converted to a presentation timestamp.
    bytes_played: u64,
    /// Input seek offset (ffmpeg `-ss` before `-i` jumps the demuxer).
    seek_base_ms: u64,
    source: PathBuf,
    map_index: usize,
    /// Playback speed applied with an `atempo` filter (pitch preserved).
    speed: f64,
    hwaccel: String,
    /// Optional output format override so the decoder matches the audio
    /// device exactly (avoids a channel-count mismatch in the cpal ring).
    force_rate: Option<u32>,
    force_channels: Option<u16>,
}

impl FfmpegAudio {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        Self::open_with_hw(path, "auto", 0)
    }

    /// `hwaccel`: "auto"|"vaapi"|"cuda"|"qsv"|"d3d11va"|"none".
    pub fn open_with_hw(path: &Path, hwaccel: &str, map_index: usize) -> Result<Self, MediaError> {
        Self::open_with(path, hwaccel, map_index, 1.0)
    }

    /// Open an audio decoder at `speed` (1.0 = unchanged, pitch preserved
    /// for other rates through `atempo`).
    pub fn open_with(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        speed: f64,
    ) -> Result<Self, MediaError> {
        Self::open_internal(path, hwaccel, map_index, speed, None)
    }

    /// Open and force the output to the device's rate/channel count.
    pub fn open_for_device(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        speed: f64,
        rate: u32,
        channels: u16,
    ) -> Result<Self, MediaError> {
        Self::open_internal(path, hwaccel, map_index, speed, Some((rate, channels)))
    }
}

fn push_network_opts(cmd: &mut Command, path: &Path) {
    let source = path.to_string_lossy();
    let lower = source.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        // Keep HTTP/HLS streams alive across short network stalls instead of
        // treating a dropped read as end-of-file.
        cmd.args([
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_delay_max",
            "5",
        ]);
    } else if lower.starts_with("rtsp://") {
        cmd.args(["-rtsp_transport", "tcp"]);
    }
}

impl FfmpegAudio {
    fn open_internal(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        speed: f64,
        format: Option<(u32, u16)>,
    ) -> Result<Self, MediaError> {
        let info = probe(path)?;
        let track = info
            .audio
            .get(map_index)
            .cloned()
            .ok_or_else(|| MediaError::Unsupported("no audio track".into()))?;
        let (force_rate, force_channels) = match format {
            Some((r, c)) => (Some(r), Some(c)),
            None => (None, None),
        };
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "quiet", "-nostdin"]);
        push_hwaccel(&mut cmd, hwaccel);
        push_network_opts(&mut cmd, path);
        cmd.arg("-i").arg(path);
        cmd.args(["-map", &format!("a:{map_index}")]);
        if let Some(filter) = atempo_filter(speed) {
            cmd.args(["-af", &filter]);
        }
        if let Some(r) = force_rate {
            cmd.args(["-ar", &r.to_string()]);
        }
        if let Some(c) = force_channels {
            cmd.args(["-ac", &c.to_string()]);
        }
        cmd.args(["-f", "f32le", "-acodec", "pcm_f32le", "-"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(MediaError::Io)?;
        let stdout = child.stdout.take();
        Ok(Self {
            child,
            stdout,
            info,
            channels: force_channels.or(track.channels).unwrap_or(2),
            sample_rate: force_rate.or(track.sample_rate).unwrap_or(48_000),
            bytes_played: 0,
            seek_base_ms: 0,
            source: path.to_path_buf(),
            map_index,
            speed,
            hwaccel: hwaccel.to_string(),
            force_rate,
            force_channels,
        })
    }

    /// Change the playback rate, restarting at the current media position.
    pub fn set_speed(&mut self, speed: f64) -> Result<(), MediaError> {
        if (speed - self.speed).abs() < 1e-3 {
            return Ok(());
        }
        self.speed = speed;
        let pos = self.seek_base_ms
            + (self.bytes_played / (self.channels as u64 * 4)) * 1000 / self.sample_rate as u64;
        self.restart(pos)
    }

    fn restart(&mut self, from_ms: u64) -> Result<(), MediaError> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "quiet", "-nostdin"]);
        if from_ms > 0 {
            cmd.arg("-ss").arg(format!("{}", from_ms as f64 / 1000.0));
        }
        push_hwaccel(&mut cmd, &self.hwaccel);
        push_network_opts(&mut cmd, &self.source);
        cmd.arg("-i").arg(&self.source);
        cmd.args(["-map", &format!("a:{}", self.map_index)]);
        if let Some(filter) = atempo_filter(self.speed) {
            cmd.args(["-af", &filter]);
        }
        if let Some(r) = self.force_rate {
            cmd.args(["-ar", &r.to_string()]);
        }
        if let Some(c) = self.force_channels {
            cmd.args(["-ac", &c.to_string()]);
        }
        cmd.args(["-f", "f32le", "-acodec", "pcm_f32le", "-"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(MediaError::Io)?;
        self.stdout = child.stdout.take();
        self.child = child;
        self.bytes_played = 0;
        self.seek_base_ms = from_ms;
        Ok(())
    }
}

impl AudioSource for FfmpegAudio {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_block(&mut self) -> Result<Option<AudioBlock>, MediaError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| MediaError::Decode("closed".into()))?;
        let frame_bytes = 4096usize * self.channels as usize * 4;
        let mut buf = vec![0u8; frame_bytes];
        let mut filled = 0usize;
        while filled < frame_bytes {
            match stdout.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(MediaError::Io(e)),
            }
        }
        if filled == 0 {
            return Ok(None);
        }
        let usable = filled - (filled % (self.channels as usize * 4));
        let mut samples = Vec::with_capacity(usable / 4);
        for chunk in buf[..usable].chunks_exact(4) {
            samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        let pts_ms = self.seek_base_ms
            + (self.bytes_played / (self.channels as u64 * 4)) * 1000 / self.sample_rate as u64;
        self.bytes_played += usable as u64;
        Ok(Some(AudioBlock {
            samples,
            channels: self.channels,
            sample_rate: self.sample_rate,
            pts_ms: Some(pts_ms),
        }))
    }

    fn seek_ms(&mut self, ms: u64) -> Result<(), MediaError> {
        self.restart(ms)
    }
}

impl Drop for FfmpegAudio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Video source piping raw yuv420p frames out of `ffmpeg`.
pub struct FfmpegVideo {
    child: Child,
    stdout: Option<ChildStdout>,
    info: MediaInfo,
    width: u32,
    height: u32,
    fps: f64,
    frame_index: u64,
    seek_base_ms: u64,
    source: PathBuf,
    map_index: usize,
    frame_bytes: usize,
    hwaccel: String,
    /// Extra ffmpeg video filters (picture adjustments, rotation, ...).
    filters: String,
}

impl FfmpegVideo {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        Self::open_with_hw(path, "auto", 0)
    }

    pub fn open_with_hw(path: &Path, hwaccel: &str, map_index: usize) -> Result<Self, MediaError> {
        Self::open_with_hw_filters(path, hwaccel, map_index, "")
    }

    /// Open with an ffmpeg filter chain applied to the decoded picture.
    pub fn open_with_hw_filters(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        filters: &str,
    ) -> Result<Self, MediaError> {
        let info = probe(path)?;
        let track = info
            .video
            .get(map_index)
            .cloned()
            .ok_or_else(|| MediaError::Unsupported("no video track".into()))?;
        let mut width = track.width.unwrap_or(0);
        let mut height = track.height.unwrap_or(0);
        if width == 0 || height == 0 {
            return Err(MediaError::Unsupported(
                "video track has no dimensions".into(),
            ));
        }
        // A quarter-turn (an odd number of transpose filters) swaps the raw
        // output dimensions; 180 degrees leaves them unchanged.
        let compact: String = filters.chars().filter(|c| !c.is_whitespace()).collect();
        let turns = compact.matches("transpose=1").count() + compact.matches("transpose=2").count();
        if turns % 2 == 1 {
            std::mem::swap(&mut width, &mut height);
        }
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "quiet", "-nostdin"]);
        push_hwaccel(&mut cmd, hwaccel);
        push_network_opts(&mut cmd, path);
        cmd.arg("-i").arg(path);
        cmd.args(["-map", &format!("v:{map_index}")]);
        if !filters.is_empty() {
            cmd.args(["-vf", filters]);
        }
        cmd.args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(MediaError::Io)?;
        let stdout = child.stdout.take();
        Ok(Self {
            child,
            stdout,
            info,
            width,
            height,
            fps: track.fps.unwrap_or(25.0),
            frame_index: 0,
            seek_base_ms: 0,
            source: path.to_path_buf(),
            map_index,
            frame_bytes: width as usize * height as usize * 3 / 2,
            hwaccel: hwaccel.to_string(),
            filters: filters.to_string(),
        })
    }

    /// Pixel dimensions of the decoded track.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Frame rate used to assign presentation timestamps.
    pub fn fps(&self) -> f64 {
        self.fps
    }

    fn restart(&mut self, from_ms: u64) -> Result<(), MediaError> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "quiet", "-nostdin"]);
        if from_ms > 0 {
            cmd.arg("-ss").arg(format!("{}", from_ms as f64 / 1000.0));
        }
        push_hwaccel(&mut cmd, &self.hwaccel);
        push_network_opts(&mut cmd, &self.source);
        cmd.arg("-i").arg(&self.source);
        cmd.args(["-map", &format!("v:{}", self.map_index)]);
        if !self.filters.is_empty() {
            cmd.args(["-vf", &self.filters]);
        }
        cmd.args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(MediaError::Io)?;
        self.stdout = child.stdout.take();
        self.child = child;
        self.frame_index = 0;
        self.seek_base_ms = from_ms;
        Ok(())
    }
}

impl VideoSource for FfmpegVideo {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| MediaError::Decode("closed".into()))?;
        let mut buf = vec![0u8; self.frame_bytes];
        let mut filled = 0usize;
        while filled < self.frame_bytes {
            match stdout.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(MediaError::Io(e)),
            }
        }
        if filled < self.frame_bytes {
            return Ok(None);
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let y_size = w * h;
        let c_size = (w / 2) * (h / 2);
        let y = buf[..y_size].to_vec();
        let u = buf[y_size..y_size + c_size].to_vec();
        let v = buf[y_size + c_size..y_size + 2 * c_size].to_vec();
        let pts_ms =
            self.seek_base_ms + (self.frame_index as f64 * 1000.0 / self.fps).round() as u64;
        self.frame_index += 1;
        Ok(Some(VideoFrame {
            width: self.width,
            height: self.height,
            pts_ms,
            data: FrameData::Yuv420 {
                y,
                u,
                v,
                stride_y: w,
                stride_u: w / 2,
                stride_v: w / 2,
            },
        }))
    }

    fn seek_ms(&mut self, ms: u64) -> Result<(), MediaError> {
        self.restart(ms)
    }
}

impl Drop for FfmpegVideo {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Video source that lets FFmpeg do the whole conversion chain and hands
/// the renderer ready-to-upload BGRA frames at exactly the requested size.
///
/// This is the GUI fast path. PotMPV's renderer also receives a decoded,
/// converted surface from its FFmpeg decoder (ffcodec64.dll) instead of
/// re-implementing YUV->RGB in the player; here `-vf ...,format=bgra`
/// delegates color conversion and scaling to swscale/libavfilter, which is
/// SIMD-optimised and can run on the decode thread ahead of the clock.
pub struct ScaledVideo {
    child: Child,
    stdout: Option<ChildStdout>,
    out_w: u32,
    out_h: u32,
    fps: f64,
    frame_index: u64,
    seek_base_ms: u64,
    frame_words: usize,
}

impl ScaledVideo {
    /// `filters` is the full libavfilter chain, including the final
    /// `scale=...` and `format=bgra`. `start_ms` seeks before opening so
    /// the first frame is already at the requested position.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        filters: &str,
        start_ms: u64,
        out_w: u32,
        out_h: u32,
    ) -> Result<Self, MediaError> {
        let info = probe(path)?;
        let track = info
            .video
            .get(map_index)
            .cloned()
            .ok_or_else(|| MediaError::Unsupported("no video track".into()))?;
        let out_w = out_w.max(2);
        let out_h = out_h.max(2);
        let child = Self::spawn_ffmpeg(path, hwaccel, map_index, filters, start_ms)?;
        let mut me = Self {
            child,
            stdout: None,
            out_w,
            out_h,
            fps: track.fps.unwrap_or(25.0).max(1.0),
            frame_index: 0,
            seek_base_ms: start_ms,
            frame_words: out_w as usize * out_h as usize,
        };
        me.stdout = me.child.stdout.take();
        Ok(me)
    }

    fn spawn_ffmpeg(
        path: &Path,
        hwaccel: &str,
        map_index: usize,
        filters: &str,
        start_ms: u64,
    ) -> Result<Child, MediaError> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "error", "-nostdin"]);
        if start_ms > 0 {
            cmd.args(["-ss", &format!("{:.3}", start_ms as f64 / 1000.0)]);
        }
        push_hwaccel(&mut cmd, hwaccel);
        push_network_opts(&mut cmd, path);
        cmd.arg("-i").arg(path);
        cmd.args(["-map", &format!("v:{map_index}")]);
        cmd.args(["-an", "-sn", "-dn"]);
        if !filters.is_empty() {
            cmd.args(["-vf", filters]);
        }
        cmd.args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        cmd.spawn().map_err(MediaError::Io)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.out_w, self.out_h)
    }

    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// Decode the next frame as packed BGRA words. Reuses one allocation
    /// per call because the renderer keeps the frame while it is shown.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| MediaError::Decode("closed".into()))?;
        let mut pixels = vec![0u32; self.frame_words];
        let bytes = bytemuck::cast_slice_mut::<u32, u8>(pixels.as_mut_slice());
        let mut filled = 0usize;
        while filled < bytes.len() {
            match stdout.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(MediaError::Io(e)),
            }
        }
        if filled < bytes.len() {
            return Ok(None);
        }
        let pts_ms =
            self.seek_base_ms + (self.frame_index as f64 * 1000.0 / self.fps).round() as u64;
        self.frame_index += 1;
        Ok(Some(VideoFrame {
            width: self.out_w,
            height: self.out_h,
            pts_ms,
            data: FrameData::Bgra32(pixels),
        }))
    }
}

impl Drop for ScaledVideo {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atempo_chains_outside_single_stage_range() {
        assert_eq!(atempo_filter(1.0), None);
        assert_eq!(atempo_filter(1.5).as_deref(), Some("atempo=1.500000"));
        assert_eq!(atempo_filter(4.0).as_deref(), Some("atempo=2,atempo=2"));
        assert_eq!(
            atempo_filter(0.25).as_deref(),
            Some("atempo=0.5,atempo=0.5")
        );
    }

    #[test]
    fn parses_ffprobe_json_shape() {
        let text = r#"{
          "streams": [
            {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
             "avg_frame_rate":"30000/1001","pix_fmt":"yuv420p"},
            {"codec_type":"audio","codec_name":"aac","sample_rate":"48000",
             "channels":2,"bit_rate":"128000","tags":{"language":"eng"}}
          ],
          "format": {"format_name":"matroska,webm","duration":"12.5"}
        }"#;
        let info = parse_ffprobe_json(text, Path::new("/x/movie.mkv")).unwrap();
        assert_eq!(info.container, "matroska,webm");
        assert_eq!(info.duration_ms, Some(12_500));
        assert_eq!(info.video.len(), 1);
        assert_eq!(info.video[0].width, Some(1920));
        assert!((info.video[0].fps.unwrap() - 29.97).abs() < 0.01);
        assert_eq!(info.audio[0].channels, Some(2));
        assert_eq!(info.audio[0].language.as_deref(), Some("eng"));
    }

    #[test]
    fn probe_and_decode_wav_through_ffmpeg_if_available() {
        // Requires ffmpeg on PATH; skipped silently otherwise.
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            eprintln!("ffmpeg not on PATH, skipping");
            return;
        }
        let p = std::env::temp_dir().join("pot-ffmpeg-test.wav");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "quiet",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-ar",
                "8000",
                "-ac",
                "2",
            ])
            .arg(&p)
            .status()
            .unwrap();
        assert!(status.success());
        let mut src = FfmpegAudio::open(&p).unwrap();
        let mut total = 0u64;
        while let Some(b) = src.next_block().unwrap() {
            assert_eq!(b.sample_rate, 8_000);
            total += b.samples.len() as u64;
        }
        assert!(total >= 8_000 * 2, "one second of samples, got {total}");
        let _ = std::fs::remove_file(&p);
    }
}
