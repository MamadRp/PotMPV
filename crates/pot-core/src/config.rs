//! Player configuration, mirroring PotMPV's option surface (renderer
//! selection, hardware decode, subtitle behaviour, playback defaults).
//! Stored as TOML; every field has the PotMPV default so a missing key
//! behaves like a fresh install.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoRenderer {
    /// Auto-pick the best available GPU path (PotMPV default).
    #[default]
    Auto,
    /// Software present (portable fallback; replaces D3D9-era paths).
    Software,
    /// GPU present via wgpu (Vulkan on Linux, D3D12 on Windows, Metal on macOS).
    Gpu,
    /// OpenGL context (legacy compatibility path).
    OpenGl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HwDecode {
    #[default]
    Auto,
    Off,
    Vaapi,
    Nvdec,
    Amf,
    Qsv,
    Dxva2,
    D3d11va,
    D3d12va,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioBackend {
    /// Default system audio (WASAPI on Windows, PipeWire/ALSA on Linux).
    #[default]
    System,
    /// Explicit ALSA device (Linux low-latency).
    Alsa,
    /// Null output (headless tests, transcoding).
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AspectMode {
    /// Fit inside the window with letterbox/pillarbox (default).
    #[default]
    Fit,
    /// Fill the window, cropping the source.
    Crop,
    /// Stretch to the window (distorts).
    Stretch,
    /// Keep 16:9 regardless of source.
    Keep16x9,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleConfig {
    pub enabled: bool,
    pub font_family: String,
    pub font_scale: f32,
    /// Extra vertical offset in pixels (PotMPV's subtitle position).
    pub y_offset: i32,
    /// Force a text encoding when the file has none.
    pub default_encoding: String,
    /// Text colour, `#RRGGBB` (mpv `sub-color`).
    pub color: String,
    /// Font size (mpv `sub-font-size`, default 55).
    pub font_size: u32,
    /// Outline thickness (mpv `sub-border-size`).
    pub border_size: f32,
    /// Outline colour, `#RRGGBB` (mpv `sub-border-color`).
    pub border_color: String,
    /// `outline-and-shadow` or `opaque-box` (mpv `sub-border-style`).
    pub border_style: String,
    /// Shadow offset (mpv `sub-shadow-offset`).
    pub shadow_offset: f32,
    /// Background box colour `#AARRGGBB` (mpv `sub-back-color`).
    pub back_color: String,
}

impl Default for SubtitleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            font_family: "sans-serif".into(),
            font_scale: 1.0,
            y_offset: 0,
            default_encoding: "utf-8".into(),
            color: "#FFFFFF".into(),
            font_size: 55,
            border_size: 3.0,
            border_color: "#000000".into(),
            border_style: "outline-and-shadow".into(),
            shadow_offset: 0.0,
            back_color: "#00000000".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerConfig {
    pub volume: i32,
    pub muted: bool,
    pub speed: f64,
    pub repeat: String,
    pub shuffle: bool,
    pub renderer: VideoRenderer,
    pub hw_decode: HwDecode,
    pub audio_backend: AudioBackend,
    pub aspect: AspectMode,
    pub subtitle: SubtitleConfig,
    /// Auto-advance to the next playlist item (PotMPV's "Play all files").
    pub auto_advance: bool,
    /// Resume from the last position on reopen.
    pub remember_position: bool,
    /// Preferred audio track language (ISO 639-1, empty = first track).
    pub preferred_audio_lang: String,
    /// Preferred subtitle language; "off" disables subtitle auto-select.
    pub preferred_subtitle_lang: String,
    /// Sleep timer in minutes (0 = disabled).
    pub sleep_timer_min: u32,
    /// Streaming read-ahead cache in seconds (mpv `cache-secs`).
    pub cache_secs: u32,
    /// Audio delay in milliseconds (+ = audio later).
    pub audio_delay_ms: i64,
    /// Subtitle delay in milliseconds (+ = subtitles later).
    pub sub_delay_ms: i64,
    /// Picture rotation: 0, 90, 180 or 270 degrees.
    pub rotate: u32,
    /// Deinterlacing on/off.
    pub deinterlace: bool,
    /// Volume normalization (ffmpeg dynaudnorm via mpv `af`).
    pub audio_normalize: bool,
    #[serde(default)]
    pub time_remaining: bool,
    /// Resize the window to fit each video on load (PotPlayer-style),
    /// never larger than the screen.
    #[serde(default = "default_true")]
    pub auto_resize_window: bool,
    /// Ctrl+V with a copied link/file path starts playing it.
    #[serde(default = "default_true")]
    pub paste_to_play: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            speed: 1.0,
            repeat: "off".into(),
            shuffle: false,
            renderer: VideoRenderer::Auto,
            hw_decode: HwDecode::Auto,
            audio_backend: AudioBackend::System,
            aspect: AspectMode::Fit,
            subtitle: SubtitleConfig::default(),
            auto_advance: true,
            remember_position: false,
            preferred_audio_lang: String::new(),
            preferred_subtitle_lang: String::new(),
            sleep_timer_min: 0,
            cache_secs: 30,
            audio_delay_ms: 0,
            sub_delay_ms: 0,
            rotate: 0,
            deinterlace: false,
            audio_normalize: false,
            time_remaining: false,
            auto_resize_window: true,
            paste_to_play: true,
        }
    }
}

impl PlayerConfig {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        toml::from_str(&text).map_err(|e| e.to_string())
    }

    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_fresh_install() {
        let c = PlayerConfig::default();
        assert_eq!(c.volume, 100);
        assert!(!c.muted);
        assert_eq!(c.speed, 1.0);
        assert!(c.auto_advance);
        assert_eq!(c.renderer, VideoRenderer::Auto);
        assert_eq!(c.hw_decode, HwDecode::Auto);
        assert_eq!(c.aspect, AspectMode::Fit);
        assert!(c.auto_resize_window);
        assert!(c.paste_to_play);
    }

    #[test]
    fn old_config_without_new_keys_defaults_on() {
        let c: PlayerConfig = toml::from_str("volume = 55\n").unwrap();
        assert_eq!(c.volume, 55);
        assert!(c.auto_resize_window);
        assert!(c.paste_to_play);
        let mut off = PlayerConfig::default();
        off.auto_resize_window = false;
        off.paste_to_play = false;
        let back: PlayerConfig = toml::from_str(&toml::to_string(&off).unwrap()).unwrap();
        assert!(!back.auto_resize_window);
        assert!(!back.paste_to_play);
    }

    #[test]
    fn roundtrip_through_toml() {
        let mut c = PlayerConfig::default();
        c.volume = 42;
        c.speed = 1.5;
        c.renderer = VideoRenderer::Gpu;
        c.hw_decode = HwDecode::Vaapi;
        c.subtitle.font_scale = 1.25;
        let text = toml::to_string(&c).unwrap();
        let back: PlayerConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.volume, 42);
        assert_eq!(back.speed, 1.5);
        assert_eq!(back.renderer, VideoRenderer::Gpu);
        assert_eq!(back.hw_decode, HwDecode::Vaapi);
        assert_eq!(back.subtitle.font_scale, 1.25);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let p = std::env::temp_dir().join("pot-config-never-exists.toml");
        let _ = std::fs::remove_file(&p);
        let c = PlayerConfig::load(&p).unwrap();
        assert_eq!(c.volume, 100);
    }

    #[test]
    fn save_then_load() {
        let p = std::env::temp_dir().join("pot-config-roundtrip.toml");
        let mut c = PlayerConfig::default();
        c.volume = 7;
        c.audio_backend = AudioBackend::Null;
        c.save(&p).unwrap();
        let back = PlayerConfig::load(&p).unwrap();
        assert_eq!(back.volume, 7);
        assert_eq!(back.audio_backend, AudioBackend::Null);
        let _ = std::fs::remove_file(&p);
    }
}
