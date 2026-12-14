//! Player chrome: an optional user-supplied `.dsf` skin, with the
//! built-in flat control bar as the default/fallback. No skin assets
//! ship with PotMPV; drop your own `Default.dsf` in
//! `~/.config/pot/` (see `find_default_skin`) to use one.
//!
//! The playback loop only knows "video pixels in, window pixels out"; this
//! module owns the dock layout, mouse hit-testing and the small OSD text
//! layer (title/time/toast) that PotMPV draws over the picture.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::chrome;
use crate::panels::{Playlist, PlaylistHit};
use crate::text::visual_text;
use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use pot_gui::window::MouseKind;
use pot_skin::{
    draw_text_shadow, fill_rect, fill_rect_alpha, Rect, SkinHit, SkinLayout, SkinPackage,
    SkinRenderer, SkinState, SkinVars,
};

pub struct Ui {
    skin: Option<SkinRenderer>,
    skin_size: (u32, u32),
    layout_name: String,
    skin_path: Option<PathBuf>,
    title: String,
    hover: Option<(f64, f64)>,
    media_codec: String,
    media_audio: String,
    media_channels: u32,
    media_hw: bool,
    media_hdr: bool,
    /// Live network rate label ("2.4 MB/s") for the skin download-rate
    /// box; empty hides the box (local files show nothing).
    net_speed: String,
    time_remaining: bool,
    playlist: Playlist,
    /// Save button in the bottom bar, only while streaming.
    save_visible: bool,
    save_label: String,
    downloads_open: bool,
    downloads: Vec<DownloadView>,
    panel: PanelKind,
    panel_input: String,
    telegram_stage: TelegramStage,
    telegram_message: String,
    telegram_qr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    None,
    Downloads,
    Telegram,
    OpenUrl,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramStage {
    ApiId,
    ApiHash,
    Qr,
    Password,
    Done,
    Error,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelHit {
    Close,
    Paste,
    Primary,
    OpenSite,
    OpenBot,
    OpenFolder(usize),
    Consumed,
}

/// One row of the download-manager panel.
#[derive(Debug, Clone, Default)]
pub struct DownloadView {
    pub title: String,
    pub percent: Option<f64>,
    pub speed: String,
    pub eta: String,
    pub dir: String,
    pub file: Option<String>,
    pub error: Option<String>,
    pub finished: bool,
}

impl Ui {
    pub fn new(skin_path: Option<&Path>, layout: Option<&str>, width: u32, height: u32) -> Self {
        // A user-supplied .dsf skin wins when present; otherwise the
        // built-in chrome is the look.
        let mut ui = Self {
            skin: None,
            skin_size: (width.max(1), height.max(1)),
            layout_name: layout.unwrap_or("VideoSkin.xml").to_string(),
            skin_path: None,
            title: String::new(),
            hover: None,
            media_codec: String::new(),
            media_audio: String::new(),
            media_channels: 0,
            media_hw: false,
            media_hdr: false,
            net_speed: String::new(),
            time_remaining: false,
            playlist: Playlist::default(),
            save_visible: false,
            save_label: "Save".into(),
            downloads_open: false,
            downloads: Vec::new(),
            panel: PanelKind::None,
            panel_input: String::new(),
            telegram_stage: TelegramStage::ApiId,
            telegram_message: String::new(),
            telegram_qr: String::new(),
        };
        let found = skin_path.map(Path::to_path_buf).or_else(find_default_skin);
        if let Some(path) = found {
            match load_skin(&path, layout, width, height) {
                Ok((renderer, name)) => {
                    ui.layout_name = name;
                    ui.skin = Some(renderer);
                    ui.skin_path = Some(path);
                    ui.apply_codec_boxes();
                    return ui;
                }
                Err(e) => eprintln!("pot: skin {}: {e}; using built-in chrome", path.display()),
            }
        }
        ui.apply_codec_boxes();
        ui
    }

    pub fn skin_path(&self) -> Option<&Path> {
        self.skin_path.as_deref()
    }

    /// Height of the title bar drawn by the player itself.
    pub fn title_bar_height(&self) -> f64 {
        self.skin
            .as_ref()
            .map(|s| s.video_rect().y.max(0) as f64)
            .unwrap_or(chrome::TITLE_H as f64)
    }

    pub fn is_native(&self) -> bool {
        self.skin.is_none()
    }

    /// True when the loaded skin has its own `CMD_TITLE_MESSAGE` label, so the
    /// file name is drawn inside that label and not by `draw_overlay`.
    pub fn has_title_label(&self) -> bool {
        self.skin.as_ref().map_or(false, |s| {
            s.labels().iter().any(|l| l.cmd == "CMD_TITLE_MESSAGE")
        })
    }

    pub fn set_title(&mut self, title: &str) {
        if self.title != title {
            self.title = title.to_string();
        }
    }

    pub fn set_hover(&mut self, x: f64, y: f64) {
        self.hover = Some((x, y));
    }

    /// Value of a slider being dragged, even when the pointer left it.
    pub fn drag_value(&self, seek: bool, x: f64) -> Option<f32> {
        if let Some(skin) = self.skin.as_ref() {
            return skin.slider_fraction(seek, x as i32);
        }
        let layout = chrome::Layout::new(self.skin_size.0, self.skin_size.1);
        Some(if seek {
            layout.seek_fraction(x)
        } else {
            layout.volume_fraction(x)
        })
    }

    pub fn layout_name(&self) -> &str {
        &self.layout_name
    }

    /// Size the video must be composed at for the current window size.
    pub fn video_size(&mut self, width: u32, height: u32) -> (u32, u32) {
        let width = width.max(1);
        let height = height.max(1);
        if let Some(skin) = self.skin.as_mut() {
            if self.skin_size != (width, height) {
                skin.resize(width, height);
                self.skin_size = (width, height);
            }
            let r = skin.video_rect();
            return (r.w.max(1), r.h.max(1));
        }
        self.skin_size = (width, height);
        let r = chrome::Layout::new(width, height).video();
        (r.w, r.h)
    }

    pub fn video_rect(&self, width: u32, height: u32) -> Rect {
        if let Some(skin) = self.skin.as_ref() {
            return skin.video_rect();
        }
        chrome::Layout::new(width, height).video()
    }

    pub fn scale(&self) -> f32 {
        self.skin.as_ref().map(|s| s.scale()).unwrap_or(1.0)
    }

    /// Scale for menus/panels. Their base sizes are already the readable
    /// ones (menu text ~19px, panel text ~15px at 100% DPI), so they
    /// follow DPI directly without the old chrome boost.
    pub fn menu_scale(&self) -> f32 {
        self.scale().clamp(0.85, 1.6)
    }

    /// Follow the window's DPI scale (1.0 = 96 dpi), with `POT_SCALE` as a
    /// manual override for displays the window manager reports wrongly.
    /// Menus, panels and skin chrome all read this one scale, so text grows
    /// with the display instead of staying at a fixed tiny size.
    pub fn set_dpi_scale(&mut self, dpi: f32) {
        let override_scale = std::env::var("POT_SCALE")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| *v > 0.0);
        // Original proportions: slim bars, proportionate buttons, video
        // dominates. Scaling the whole skin 2x to enlarge text made the
        // bars chunky and cheap-looking; instead the skin stays at DPI
        // scale and only the *fonts* drawn into it are boosted (see
        // draw_skin_labels / draw_overlay). POT_SCALE overrides.
        let scale = override_scale.unwrap_or(dpi).clamp(0.75, 3.5);
        if let Some(skin) = self.skin.as_mut() {
            skin.set_scale(scale);
        }
    }

    /// The video area after the playlist dock takes its share. libmpv's
    /// native child must use exactly this rectangle, otherwise the panel is
    /// hidden behind the video surface.
    pub fn video_output_rect(&self, width: u32, height: u32, fullscreen: bool) -> Rect {
        let base = self.video_base_rect(width, height, fullscreen);
        if !self.playlist.is_open() {
            return base;
        }
        let panel = self.playlist_rect(width, height, fullscreen);
        Rect {
            x: base.x,
            y: base.y,
            w: base.w.saturating_sub(panel.w).max(1),
            h: base.h,
        }
    }

    fn video_base_rect(&self, width: u32, height: u32, fullscreen: bool) -> Rect {
        if fullscreen {
            Rect {
                x: 0,
                y: 0,
                w: width.max(1),
                h: height.max(1),
            }
        } else {
            self.video_rect(width, height)
        }
    }

    pub fn playlist_rect(&self, width: u32, height: u32, fullscreen: bool) -> Rect {
        let base = self.video_base_rect(width, height, fullscreen);
        let mut pw = Playlist::width(self.menu_scale()).min((base.w / 2).max(1));
        if base.w > 260 {
            pw = pw.min(base.w - 220);
        }
        pw = pw.max(1);
        Rect {
            x: base.x + base.w as i32 - pw as i32,
            y: base.y,
            w: pw,
            h: base.h,
        }
    }

    pub fn playlist_open(&self) -> bool {
        self.playlist.is_open()
    }

    pub fn set_playlist(&mut self, items: &[String], current: usize) {
        self.playlist.set_items(items, current);
    }

    pub fn set_playlist_watched(&mut self, watched: Vec<Option<(u64, u64, bool)>>) {
        self.playlist.set_watched(watched);
    }

    pub fn playlist_browser_is_file(&self, index: usize) -> bool {
        self.playlist.browser_is_file(index)
    }

    /// Advance panel smooth-scroll; true while still animating.
    pub fn playlist_tick(&mut self) -> bool {
        self.playlist.tick()
    }

    pub fn toggle_playlist(&mut self) {
        self.playlist.toggle();
    }

    pub fn close_playlist(&mut self) {
        self.playlist.close();
    }

    pub fn playlist_search_active(&self) -> bool {
        self.playlist.is_open() && self.playlist.search_active()
    }

    pub fn playlist_search_push(&mut self, ch: char) {
        self.playlist.search_push(ch);
    }

    pub fn playlist_search_backspace(&mut self) {
        self.playlist.search_backspace();
    }

    pub fn playlist_search_escape(&mut self) {
        self.playlist.search_escape();
    }

    /// Browser row activated: folder navigates inside the panel (None),
    /// media file returns its path for playback.
    pub fn playlist_browser_activate(&mut self, index: usize) -> Option<String> {
        self.playlist.browser_activate(index)
    }

    pub fn playlist_hit(
        &mut self,
        x: f64,
        y: f64,
        width: u32,
        height: u32,
        fullscreen: bool,
    ) -> Option<PlaylistHit> {
        if !self.playlist.is_open() {
            return None;
        }
        let rect = self.playlist_rect(width, height, fullscreen);
        self.playlist.hit(rect, x, y, self.menu_scale())
    }

    pub fn playlist_scroll(&mut self, delta: f32, width: u32, height: u32, fullscreen: bool) {
        if !self.playlist.is_open() {
            return;
        }
        let rect = self.playlist_rect(width, height, fullscreen);
        self.playlist.scroll_by(delta, rect, self.menu_scale());
    }

    pub fn draw_playlist(&self, frame: &mut [u32], width: u32, height: u32, fullscreen: bool) {
        if !self.playlist.is_open() {
            return;
        }
        let rect = self.playlist_rect(width, height, fullscreen);
        self.playlist
            .draw(frame, width, height, rect, self.menu_scale(), self.hover);
    }

    /// Compose the final window frame from a video-sized RGB buffer.
    pub fn compose(
        &mut self,
        video: &[u32],
        state: &SkinState,
        width: u32,
        height: u32,
    ) -> Vec<u32> {
        if let Some(skin) = self.skin.as_mut() {
            skin.set_hover(self.hover.map(|(x, y)| (x as i32, y as i32)));
            return skin.render_with_state(Some(video), state);
        }
        self.compose_native(video, state, width, height)
    }

    /// True when the loaded skin declares live text slots, so the player
    /// should fill those instead of drawing a floating time readout.
    pub fn has_skin_labels(&self) -> bool {
        self.skin
            .as_ref()
            .map_or(true, |skin| !skin.labels().is_empty())
    }

    /// Codec/audio metadata shown in the skin's own bottom-bar boxes.
    /// Every box is backed by real engine data (mpv video-codec /
    /// audio-codec / audio-params / hwdec-current / video-params gamma);
    /// a box with no real data is hidden, never drawn empty.
    pub fn set_media_info(&mut self, codec: &str, audio: &str, channels: u32, hw: bool, hdr: bool) {
        self.media_codec = codec.to_string();
        self.media_audio = audio.to_string();
        self.media_channels = channels;
        self.media_hw = hw;
        self.media_hdr = hdr;
        self.apply_codec_boxes();
    }

    /// Set/clear the bottom-bar network speed readout. Empty = hidden.
    pub fn set_net_speed(&mut self, label: &str) {
        if self.net_speed != label {
            self.net_speed = label.to_string();
            self.apply_codec_boxes();
        }
    }

    fn apply_codec_boxes(&mut self) {
        let mut hidden: Vec<&str> = Vec::new();
        if self.media_codec.is_empty() {
            hidden.push("CMD_VIDEO_OUT_HW_SW_MESSAGE");
            hidden.push("CMD_VIDEO_CODEC_FOURCC_MESSAGE");
        }
        if !self.media_hdr {
            hidden.push("ID_VIDEO_PS_SMPTE_2084");
        }
        if self.media_audio.is_empty() {
            hidden.push("CMD_AUDIO_CODEC_TYPE_MESSAGE");
        }
        if self.media_channels == 0 {
            hidden.push("CMD_AUDIO_OUT_NUM_CHANNEL_MESSAGE");
        }
        // Download-rate box only appears with real network data behind it.
        if self.net_speed.is_empty() {
            hidden.push("CMD_DOWNLOAD_RATE_MESSAGE");
        }
        hidden.push("CMD_WDM_CHANNEL_MESSAGE");
        if let Some(skin) = self.skin.as_mut() {
            skin.set_hidden_cmds(&hidden);
        }
    }

    /// Fill the skin's label slots (time, total time, codec, channels).
    pub fn draw_skin_labels(
        &self,
        frame: &mut [u32],
        width: u32,
        height: u32,
        position_ms: u64,
        duration_ms: u64,
    ) {
        let Some(skin) = self.skin.as_ref() else {
            let mut badges = vec![fourcc(&self.media_codec), fourcc(&self.media_audio)];
            if self.media_channels > 0 {
                badges.push(format!("{}CH", self.media_channels));
            }
            if !self.media_codec.is_empty() {
                badges.push(if self.media_hw { "H/W" } else { "S/W" }.to_string());
            }
            let layout = chrome::Layout::new(width, height);
            layout.draw_text(frame, &self.title, position_ms, duration_ms, &badges);
            self.draw_save_button(frame, width, height);
            if duration_ms == 0 && self.title.is_empty() {
                draw_center_logo(frame, width as usize, height as usize, layout.video());
            }
            draw_window_frame(frame, width as usize, height as usize);
            return;
        };
        let w = width as usize;
        let h = height as usize;
        // Rebrand the skin title bar: stock skins bake their own product
        // name into the logo/title bitmaps, so paint over that strip with
        // the bar's own background colour and write PotMPV instead. The
        // file-name label is drawn by the loop below, on the clean strip.
        let bar_h = skin.video_rect().y;
        if bar_h >= 24 && w > 220 {
            let bg = frame
                .get((bar_h / 2) as usize * w + w / 2)
                .copied()
                .unwrap_or(0x0022_2222)
                & 0x00ff_ffff;
            // One clean label: cover the whole baked-in branding strip
            // (dropdown label + title slot) with the bar background,
            // then a single PotMPV with its dropdown arrow.
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: 0,
                    y: 0,
                    w: (w as i32 - 152).max(220) as u32,
                    h: bar_h as u32,
                },
                bg,
            );
            let px = (bar_h as f32 * 0.52).clamp(14.0, 18.0);
            draw_ttf(frame, w, h, 15, 0, bar_h, "PotMPV", px, 0x00dcdcdc, true);
            let tx = 15 + measure_text("PotMPV", px) as i32 + 8;
            let ty = bar_h / 2 - 2;
            fill_polygon_aa(
                frame,
                w,
                h,
                &[(0.0, 0.0), (9.0, 0.0), (4.5, 6.0)],
                None,
                tx as f32,
                ty as f32,
                1.0,
                0x00bc_bccc,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: tx + 20,
                    y: 4,
                    w: 1,
                    h: (bar_h - 8) as u32,
                },
                0x000d_0d0d,
            );
            if !self.title.is_empty() {
                let name = ellipsize(&self.title, px, 110.0);
                draw_ttf(frame, w, h, tx + 32, 0, bar_h, &name, px, 0x00dcdcdc, false);
            }
        }
        for label in skin.labels() {
            let text = match label.cmd.as_str() {
                "CMD_CURRENTTIME_MESSAGE" | "CMD_CURRENTTIME_MIN_MESSAGE" => {
                    if self.time_remaining && duration_ms > position_ms {
                        format!(
                            "-{} / {}",
                            format_time(duration_ms - position_ms),
                            format_time(duration_ms)
                        )
                    } else {
                        format!(
                            "{} / {}",
                            format_time(position_ms),
                            format_time(duration_ms)
                        )
                    }
                }
                // Total + slash are part of the compact readout above.
                "CMD_TOTALTIME_MESSAGE" | "CMD_TOTALTIME_MIN_MESSAGE" => String::new(),
                // File name lives in the skin's own title label, clipped to it.
                // Title drawn in the rebrand strip above; skip skin label.
                "CMD_TITLE_MESSAGE" => String::new(),
                "CMD_VIDEO_CODEC_FOURCC_MESSAGE" => fourcc(&self.media_codec),
                "CMD_DOWNLOAD_RATE_MESSAGE" => self.net_speed.clone(),
                "CMD_AUDIO_CODEC_TYPE_MESSAGE" => fourcc(&self.media_audio),
                "CMD_AUDIO_OUT_NUM_CHANNEL_MESSAGE" => {
                    if self.media_channels > 0 {
                        format!("{}CH", self.media_channels)
                    } else {
                        String::new()
                    }
                }
                "CMD_VIDEO_OUT_HW_SW_MESSAGE" => {
                    if self.media_codec.is_empty() {
                        String::new()
                    } else if self.media_hw {
                        "H/W".to_string()
                    } else {
                        "S/W".to_string()
                    }
                }
                _ => label.text.clone().unwrap_or_default(),
            };
            if text.is_empty() || text.trim() == "/" {
                continue;
            }
            // Font-only boost: stock labels are ~11px; draw them at a
            // legible 15px+ inside the slim original bars.
            let px = if label.cmd.contains("CURRENTTIME") {
                15.0
            } else {
                (label.font_size as f32 * 1.35).max(15.0)
            };
            let tw = measure_text(&text, px).ceil() as i32;
            // Codec boxes centre their label like the original.
            let hori = if label.cmd.contains("_MESSAGE")
                && (label.cmd.contains("CODEC")
                    || label.cmd.contains("HW_SW")
                    || label.cmd.contains("CHANNEL")
                    || label.cmd.contains("DOWNLOAD_RATE"))
            {
                1
            } else {
                label.hori
            };
            let x = match hori {
                1 => label.rect.x + (label.rect.w as i32 - tw) / 2,
                2 => label.rect.x + label.rect.w as i32 - tw - 1,
                _ => label.rect.x,
            };
            // The skin download-rate box overlaps the codec box; shift
            // the rate right of the codec boxes like the original.
            let x = if label.cmd == "CMD_DOWNLOAD_RATE_MESSAGE" {
                x + 96
            } else {
                x
            };
            let (x, top, box_h) = (x, label.rect.y, label.rect.h as i32);
            let color = if label.cmd.contains("CURRENTTIME") {
                0x00ff_ffff
            } else {
                label.color
            };
            draw_ttf(frame, w, h, x, top, box_h, &text, px, color, false);
        }
        if duration_ms == 0 && self.title.is_empty() {
            draw_center_logo(frame, w, h, skin.video_rect());
        }
        draw_crisp_icons(frame, w, h, skin);
        self.draw_save_button(frame, width, height);
        draw_window_frame(frame, w, h);
    }

    fn compose_native(
        &mut self,
        video: &[u32],
        state: &SkinState,
        width: u32,
        height: u32,
    ) -> Vec<u32> {
        let w = width as usize;
        let mut frame = vec![0u32; w * height as usize];
        let layout = chrome::Layout::new(width, height);
        let r = layout.video();
        let start = (r.y as usize * w).min(frame.len());
        let copy = (w * r.h as usize).min(video.len()).min(frame.len() - start);
        frame[start..start + copy].copy_from_slice(&video[..copy]);
        layout.draw(&mut frame, state, self.hover);
        frame
    }

    pub fn set_time_remaining(&mut self, v: bool) {
        self.time_remaining = v;
    }
    /// Click on the time readout toggles elapsed/remaining (original).
    pub fn time_hit(&self, x: f64, y: f64) -> bool {
        let Some(skin) = self.skin.as_ref() else {
            return false;
        };
        skin.labels().iter().any(|l| {
            (l.cmd.contains("CURRENTTIME") || l.cmd.contains("TOTALTIME"))
                && x >= (l.rect.x - 4) as f64
                && x <= (l.rect.x + l.rect.w as i32 + 90) as f64
                && y >= (l.rect.y - 4) as f64
                && y <= (l.rect.y + l.rect.h as i32 + 4) as f64
        })
    }
    pub fn hit(&self, x: f64, y: f64) -> Option<SkinHit> {
        if self.save_hit(x, y) {
            return Some(SkinHit::Command("CMD_SAVE_STREAM".into()));
        }
        if let Some(skin) = self.skin.as_ref() {
            // Title-bar cluster is redrawn by us (pin removed, four even
            // cells); hits must match the drawing, not the skin slots.
            let bar_h = skin.video_rect().y;
            let cluster_x = self.skin_size.0 as i32 - 152;
            if bar_h >= 24 && y >= 0.0 && y < bar_h as f64 && x >= cluster_x as f64 {
                let cell = ((x as i32 - cluster_x) / 38).clamp(0, 3);
                let cmd = [
                    "CMD_MIN_WINDOW",
                    "CMD_MAX_WINDOW",
                    "CMD_FULL_WINDOW",
                    "ID_APP_EXIT",
                ][cell as usize];
                return Some(SkinHit::Command(cmd.to_string()));
            }
            return skin.hit_test(x as i32, y as i32);
        }
        chrome::Layout::new(self.skin_size.0, self.skin_size.1).hit(x, y)
    }

    pub fn set_save_visible(&mut self, visible: bool, label: &str) {
        self.save_visible = visible;
        if self.save_label != label {
            self.save_label = label.to_string();
        }
    }
    pub fn downloads_open(&self) -> bool {
        self.panel == PanelKind::Downloads
    }
    pub fn set_downloads_open(&mut self, open: bool) {
        self.downloads_open = open;
        self.panel = if open {
            PanelKind::Downloads
        } else if self.panel == PanelKind::Downloads {
            PanelKind::None
        } else {
            self.panel
        };
    }
    pub fn set_downloads(&mut self, views: Vec<DownloadView>) {
        self.downloads = views;
    }
    pub fn panel_kind(&self) -> PanelKind {
        self.panel
    }
    pub fn panel_open(&self) -> bool {
        self.panel != PanelKind::None
    }
    pub fn close_panel(&mut self) {
        self.panel = PanelKind::None;
        self.downloads_open = false;
    }
    pub fn open_downloads_panel(&mut self) {
        self.panel = PanelKind::Downloads;
        self.downloads_open = true;
    }
    pub fn open_url_panel(&mut self) {
        self.panel = PanelKind::OpenUrl;
        self.downloads_open = false;
        self.panel_input.clear();
    }
    pub fn open_telegram_panel(&mut self, stage: TelegramStage, message: &str) {
        self.panel = PanelKind::Telegram;
        self.downloads_open = false;
        self.telegram_stage = stage;
        self.telegram_message = message.to_string();
        self.panel_input.clear();
    }
    pub fn set_telegram_stage(&mut self, stage: TelegramStage, message: &str) {
        if self.telegram_stage != stage {
            self.panel_input.clear();
        }
        self.telegram_stage = stage;
        self.telegram_message = message.to_string();
    }
    pub fn telegram_stage(&self) -> TelegramStage {
        self.telegram_stage
    }
    pub fn set_telegram_qr(&mut self, url: &str) {
        self.telegram_qr = url.to_string();
    }
    pub fn panel_input(&self) -> &str {
        &self.panel_input
    }
    pub fn panel_input_push(&mut self, c: char) {
        if !c.is_control() && self.panel_input.len() < 2048 {
            self.panel_input.push(c);
        }
    }
    pub fn panel_input_backspace(&mut self) {
        self.panel_input.pop();
    }
    pub fn panel_input_set(&mut self, v: &str) {
        self.panel_input = v.trim().chars().take(2048).collect();
    }
    pub fn panel_input_clear(&mut self) {
        self.panel_input.clear();
    }

    fn save_rect(&self) -> Option<Rect> {
        if !self.save_visible {
            return None;
        }
        let (w, h) = (self.skin_size.0 as i32, self.skin_size.1 as i32);
        if w < 420 {
            return None;
        }
        if self.skin.is_some() {
            // Clean cell left of the list button, inside the 34px
            // transport row; same flat bar, no extra frame.
            Some(Rect {
                x: w - 118,
                y: h - 30,
                w: 68,
                h: 25,
            })
        } else {
            Some(Rect {
                x: w - 252,
                y: h - 42,
                w: 68,
                h: 30,
            })
        }
    }
    pub fn save_hit(&self, x: f64, y: f64) -> bool {
        self.save_rect().map_or(false, |r| {
            x >= r.x as f64
                && x < (r.x + r.w as i32) as f64
                && y >= r.y as f64
                && y < (r.y + r.h as i32) as f64
        })
    }
    fn draw_save_button(&self, frame: &mut [u32], width: u32, height: u32) {
        let Some(r) = self.save_rect() else { return };
        let (w, h) = (width as usize, height as usize);
        let hover = self.hover.map_or(false, |(x, y)| {
            x >= r.x as f64
                && x < (r.x + r.w as i32) as f64
                && y >= r.y as f64
                && y < (r.y + r.h as i32) as f64
        });
        fill_rect(
            frame,
            w,
            h,
            r,
            if hover { 0x0038_3838 } else { 0x002c_2c2c },
        );
        // download arrow + tray, crisp white/yellow
        let cx = r.x + 14;
        let cy = r.y + r.h as i32 / 2;
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: cx - 1,
                y: cy - 7,
                w: 2,
                h: 9,
            },
            0x00fa_e100,
        );
        fill_polygon_aa(
            frame,
            w,
            h,
            &[(0.0, 0.0), (10.0, 0.0), (5.0, 6.0)],
            None,
            (cx - 5) as f32,
            (cy + 1) as f32,
            1.0,
            0x00fa_e100,
        );
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: cx - 6,
                y: cy + 8,
                w: 12,
                h: 2,
            },
            0x00fa_e100,
        );
        draw_ttf(
            frame,
            w,
            h,
            r.x + 26,
            r.y,
            r.h as i32,
            &self.save_label,
            14.0,
            0x00ff_ffff,
            false,
        );
    }

    fn panel_rect(&self) -> Rect {
        let (w, h) = (self.skin_size.0 as i32, self.skin_size.1 as i32);
        let pw = 680.min((w - 24).max(300));
        let ph = match self.panel {
            PanelKind::Telegram => 560,
            PanelKind::OpenUrl => 520,
            _ => 440,
        }
        .min((h - 24).max(300));
        Rect {
            x: ((w - pw) / 2).max(6),
            y: ((h - ph) / 2).max(6),
            w: pw as u32,
            h: ph as u32,
        }
    }
    fn btn(f: &mut [u32], w: usize, h: usize, x: i32, y: i32, bw: i32, label: &str, primary: bool) {
        fill_rect(
            f,
            w,
            h,
            Rect {
                x,
                y,
                w: bw as u32,
                h: 36,
            },
            if primary { 0x00fa_e100 } else { 0x0032_3232 },
        );
        draw_ttf(
            f,
            w,
            h,
            x + 12,
            y,
            36,
            label,
            14.0,
            if primary { 0x0011_1111 } else { 0x00ff_ffff },
            primary,
        );
    }
    fn input_box(
        &self,
        f: &mut [u32],
        w: usize,
        h: usize,
        x: i32,
        y: i32,
        bw: i32,
        placeholder: &str,
        masked: bool,
    ) {
        fill_rect(
            f,
            w,
            h,
            Rect {
                x,
                y,
                w: bw as u32,
                h: 40,
            },
            0x0012_1212,
        );
        fill_rect(
            f,
            w,
            h,
            Rect {
                x,
                y,
                w: bw as u32,
                h: 1,
            },
            0x0055_5555,
        );
        let shown = if self.panel_input.is_empty() {
            placeholder.to_string()
        } else if masked {
            "•".repeat(self.panel_input.chars().count().min(48))
        } else {
            self.panel_input.clone()
        };
        let color = if self.panel_input.is_empty() {
            0x0077_7777
        } else {
            0x00ff_ffff
        };
        // show tail of long links
        let tail: String = shown
            .chars()
            .rev()
            .take(72)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        draw_ttf(
            f,
            w,
            h,
            x + 10,
            y,
            40,
            &ellipsize(&tail, 14.0, (bw - 20) as f32),
            14.0,
            color,
            false,
        );
    }
    pub fn panel_hit(&self, x: f64, y: f64) -> Option<PanelHit> {
        if !self.panel_open() {
            return None;
        }
        let r = self.panel_rect();
        if !(x >= r.x as f64
            && x < (r.x + r.w as i32) as f64
            && y >= r.y as f64
            && y < (r.y + r.h as i32) as f64)
        {
            return None;
        }
        let lx = x as i32 - r.x;
        let ly = y as i32 - r.y;
        let pw = r.w as i32;
        if lx >= pw - 44 && ly < 44 {
            return Some(PanelHit::Close);
        }
        match self.panel {
            PanelKind::Downloads => {
                if ly >= 104 && ly < 140 {
                    if lx >= pw - 252 && lx < pw - 140 {
                        return Some(PanelHit::Paste);
                    }
                    if lx >= pw - 128 && lx < pw - 16 {
                        return Some(PanelHit::Primary);
                    }
                }
                for i in 0..self.downloads.len().min(4) {
                    let by = 156 + i as i32 * 64 + 28;
                    if lx >= pw - 128 && lx < pw - 16 && ly >= by && ly < by + 28 {
                        return Some(PanelHit::OpenFolder(i));
                    }
                }
            }
            PanelKind::Telegram => {
                let by = r.h as i32 - 56;
                if ly >= by && ly < by + 36 {
                    if lx >= 16 && lx < 176 {
                        return Some(PanelHit::OpenSite);
                    }
                    if lx >= pw - 252 && lx < pw - 140 {
                        return Some(PanelHit::Paste);
                    }
                    if lx >= pw - 128 && lx < pw - 16 {
                        return Some(PanelHit::Primary);
                    }
                }
            }
            PanelKind::OpenUrl => {
                if ly >= 238 && ly < 282 && lx >= 16 && lx < pw - 16 {
                    return Some(PanelHit::OpenBot);
                }
                let by = r.h as i32 - 64;
                if ly >= by && ly < by + 44 {
                    if lx >= pw - 292 && lx < pw - 164 {
                        return Some(PanelHit::Paste);
                    }
                    if lx >= pw - 148 && lx < pw - 16 {
                        return Some(PanelHit::Primary);
                    }
                }
            }
            PanelKind::None => {}
        }
        Some(PanelHit::Consumed)
    }
    pub fn panel_pixels(&self) -> Option<(Vec<u32>, Rect)> {
        if !self.panel_open() {
            return None;
        }
        let r = self.panel_rect();
        let (w, h) = (r.w as usize, r.h as usize);
        let pw = r.w as i32;
        let mut f = vec![0x001e_1e20u32; w * h];
        fill_rect(
            &mut f,
            w,
            h,
            Rect {
                x: 0,
                y: 0,
                w: r.w,
                h: 1,
            },
            0x00fa_e100,
        );
        let title = match self.panel {
            PanelKind::Downloads => "Downloads",
            PanelKind::Telegram => "Telegram login",
            PanelKind::OpenUrl => "Open URL",
            PanelKind::None => "",
        };
        draw_ttf(&mut f, w, h, 16, 4, 42, title, 19.0, 0x00ff_ffff, true);
        draw_ttf(&mut f, w, h, pw - 32, 4, 42, "×", 22.0, 0x00cc_cccc, false);
        match self.panel {
            PanelKind::Downloads => {
                draw_ttf(
                    &mut f,
                    w,
                    h,
                    16,
                    46,
                    24,
                    "Paste a video / Telegram link — download only, no playback:",
                    14.0,
                    0x00bb_bbbb,
                    false,
                );
                self.input_box(
                    &mut f,
                    w,
                    h,
                    16,
                    72,
                    pw - 32,
                    "https://…  (Ctrl+V or Paste)",
                    false,
                );
                Self::btn(&mut f, w, h, pw - 252, 104, 112, "Paste", false);
                Self::btn(&mut f, w, h, pw - 128, 104, 112, "Download", true);
                if self.downloads.is_empty() {
                    draw_ttf(
                        &mut f,
                        w,
                        h,
                        16,
                        164,
                        28,
                        "No downloads yet",
                        14.0,
                        0x009a_9a9a,
                        false,
                    );
                }
                for (i, d) in self.downloads.iter().take(4).enumerate() {
                    let y = 156 + i as i32 * 64;
                    let title = if d.title.is_empty() {
                        "Video".into()
                    } else {
                        d.title.clone()
                    };
                    draw_ttf(
                        &mut f,
                        w,
                        h,
                        16,
                        y,
                        24,
                        &ellipsize(&title, 15.0, (pw - 160) as f32),
                        15.0,
                        0x00ee_eeee,
                        false,
                    );
                    let pct = d.percent.unwrap_or(0.0).clamp(0.0, 100.0);
                    let status = if let Some(e) = &d.error {
                        ellipsize(e, 13.0, 420.0)
                    } else if d.finished {
                        "Saved".into()
                    } else {
                        format!(
                            "{pct:.0}%  {}  {}",
                            d.speed,
                            if d.eta.is_empty() {
                                String::new()
                            } else {
                                format!("ETA {}", d.eta)
                            }
                        )
                    };
                    draw_ttf(
                        &mut f,
                        w,
                        h,
                        16,
                        y + 24,
                        22,
                        &status,
                        13.0,
                        0x00aa_aaaa,
                        false,
                    );
                    let loc =
                        ellipsize(d.file.as_deref().unwrap_or(&d.dir), 12.0, (pw - 170) as f32);
                    draw_ttf(&mut f, w, h, 16, y + 44, 18, &loc, 12.0, 0x0077_7777, false);
                    fill_rect(
                        &mut f,
                        w,
                        h,
                        Rect {
                            x: 16,
                            y: y + 60,
                            w: (pw - 160).max(40) as u32,
                            h: 4,
                        },
                        0x0033_3333,
                    );
                    let done = (((pw - 160).max(40) as f64) * pct / 100.0) as u32;
                    if done > 0 {
                        fill_rect(
                            &mut f,
                            w,
                            h,
                            Rect {
                                x: 16,
                                y: y + 60,
                                w: done,
                                h: 4,
                            },
                            0x00fa_e100,
                        );
                    }
                    Self::btn(&mut f, w, h, pw - 128, y + 28, 112, "Open folder", false);
                }
            }
            PanelKind::OpenUrl => {
                let sections: [(&str, &str, &str); 3] = [
                    (
                        "YouTube",
                        "Paste the YouTube link in the box below.",
                        "It plays right here in the player.",
                    ),
                    (
                        "Telegram series",
                        "Tap @PotMPVbot below, forward the episode to it,",
                        "then paste the link it replies with in the box below.",
                    ),
                    (
                        "Any other stream",
                        "Paste the stream link in the box below.",
                        "HLS, direct video and bot links all work.",
                    ),
                ];
                for (i, (head, l1, l2)) in sections.iter().enumerate() {
                    let y = [58, 150, 292][i];
                    draw_ttf(&mut f, w, h, 20, y, 34, head, 22.0, 0x00fa_e100, true);
                    draw_ttf(&mut f, w, h, 20, y + 38, 30, l1, 18.0, 0x00ee_eeee, false);
                    draw_ttf(&mut f, w, h, 20, y + 66, 30, l2, 18.0, 0x00bb_bbbb, false);
                }
                fill_rect(
                    &mut f,
                    w,
                    h,
                    Rect {
                        x: 16,
                        y: 238,
                        w: (pw - 32) as u32,
                        h: 44,
                    },
                    0x0022_3a4a,
                );
                draw_ttf(
                    &mut f,
                    w,
                    h,
                    28,
                    238,
                    44,
                    "Open @PotMPVbot in Telegram  >",
                    19.0,
                    0x0066_ccff,
                    true,
                );
                self.input_box(
                    &mut f,
                    w,
                    h,
                    16,
                    r.h as i32 - 124,
                    pw - 32,
                    "Paste link here",
                    false,
                );
                let by = r.h as i32 - 64;
                Self::btn(&mut f, w, h, pw - 292, by, 128, "Paste", false);
                Self::btn(&mut f, w, h, pw - 148, by, 132, "Play", true);
            }
            PanelKind::Telegram => {
                let lines: Vec<&str> = match self.telegram_stage {
                    TelegramStage::ApiId => vec![
                        "Forward the episode file to my Telegram bot",
                        "(or send it a YouTube link). It replies with a link.",
                        "Paste that link below and it plays here with",
                        "buffering and seeking. No login, no setup —",
                        "the bot only sees what you forward to it.",
                    ],
                    TelegramStage::ApiHash => vec![
                        "Now paste your api_hash.",
                        "Stored only on this computer (owner-only file).",
                    ],
                    TelegramStage::Qr => vec![
                        "Scan with Telegram on your phone:",
                        "Settings → Devices → Link Desktop Device.",
                        "Your session stays ONLY on this computer.",
                        "PotMPV only reads the message you paste a link to;",
                        "it never sends messages or reads your chats.",
                    ],
                    TelegramStage::Password => vec![
                        "Your account has a two-step password.",
                        "Enter it to finish login. It is sent only to Telegram.",
                    ],
                    TelegramStage::Done => {
                        vec!["Logged in. Paste a t.me series link in Open URL to play it."]
                    }
                    TelegramStage::Error => vec!["Login failed. You can try again."],
                };
                for (i, l) in lines.iter().enumerate() {
                    draw_ttf(
                        &mut f,
                        w,
                        h,
                        16,
                        52 + i as i32 * 24,
                        24,
                        l,
                        14.0,
                        0x00bb_bbbb,
                        false,
                    );
                }
                if self.telegram_stage == TelegramStage::Qr && !self.telegram_qr.is_empty() {
                    if let Ok(code) = qrcode::QrCode::new(self.telegram_qr.as_bytes()) {
                        let colors = code.to_colors();
                        let n = code.width();
                        let cell = (240 / n.max(1)).max(2);
                        let size = cell * n;
                        let ox = (pw - size as i32) / 2;
                        let oy = 190;
                        fill_rect(
                            &mut f,
                            w,
                            h,
                            Rect {
                                x: ox - 10,
                                y: oy - 10,
                                w: (size + 20) as u32,
                                h: (size + 20) as u32,
                            },
                            0x00ff_ffff,
                        );
                        for yy in 0..n {
                            for xx in 0..n {
                                if colors[yy * n + xx] == qrcode::Color::Dark {
                                    fill_rect(
                                        &mut f,
                                        w,
                                        h,
                                        Rect {
                                            x: ox + (xx * cell) as i32,
                                            y: oy + (yy * cell) as i32,
                                            w: cell as u32,
                                            h: cell as u32,
                                        },
                                        0x0000_0000,
                                    );
                                }
                            }
                        }
                    }
                }
                if !self.telegram_message.is_empty() {
                    draw_ttf(
                        &mut f,
                        w,
                        h,
                        16,
                        r.h as i32 - 150,
                        24,
                        &ellipsize(&self.telegram_message, 14.0, (pw - 32) as f32),
                        14.0,
                        0x00fa_e100,
                        false,
                    );
                }
                if matches!(
                    self.telegram_stage,
                    TelegramStage::ApiId | TelegramStage::ApiHash | TelegramStage::Password
                ) {
                    let ph = match self.telegram_stage {
                        TelegramStage::ApiId => "bot link (https://.../s/CODE)",
                        TelegramStage::ApiHash => "api_hash",
                        _ => "two-step password",
                    };
                    self.input_box(
                        &mut f,
                        w,
                        h,
                        16,
                        r.h as i32 - 112,
                        pw - 32,
                        ph,
                        self.telegram_stage != TelegramStage::ApiId,
                    );
                }
                let by = r.h as i32 - 56;
                Self::btn(&mut f, w, h, 16, by, 160, "my.telegram.org", false);
                Self::btn(&mut f, w, h, pw - 252, by, 112, "Paste", false);
                let label = match self.telegram_stage {
                    TelegramStage::Qr => "Waiting…",
                    TelegramStage::Done => "Close",
                    TelegramStage::Error => "Try again",
                    _ => "Continue",
                };
                Self::btn(&mut f, w, h, pw - 128, by, 112, label, true);
            }
            PanelKind::None => {}
        }
        Some((f, r))
    }
    pub fn draw_panel(&self, frame: &mut [u32], width: u32, height: u32) {
        if let Some((pixels, r)) = self.panel_pixels() {
            for yy in 0..r.h as i32 {
                for xx in 0..r.w as i32 {
                    let dx = r.x + xx;
                    let dy = r.y + yy;
                    if dx >= 0 && dy >= 0 && dx < width as i32 && dy < height as i32 {
                        frame[dy as usize * width as usize + dx as usize] =
                            pixels[yy as usize * r.w as usize + xx as usize];
                    }
                }
            }
        }
    }
}

fn load_skin(
    path: &Path,
    layout: Option<&str>,
    width: u32,
    height: u32,
) -> Result<(SkinRenderer, String), String> {
    let package = SkinPackage::open(path)?;
    load_package(package, layout, width, height)
}

fn load_package(
    package: SkinPackage,
    layout: Option<&str>,
    width: u32,
    height: u32,
) -> Result<(SkinRenderer, String), String> {
    let layouts = package.layouts();
    let name = layout
        .map(str::to_string)
        .or_else(|| {
            layouts
                .iter()
                .find(|l| l.eq_ignore_ascii_case("VideoSkin.xml"))
                .map(|s| s.to_string())
        })
        .or_else(|| layouts.first().map(|s| s.to_string()))
        .ok_or_else(|| "no XML layout in skin".to_string())?;
    let vars = SkinVars::for_layout(&name);
    let xml = package.expand(&name, &vars)?;
    let parsed = SkinLayout::parse(&xml)?;
    let renderer = SkinRenderer::new(package, parsed, width, height);
    Ok((renderer, name))
}

/// Locate a user-supplied `.dsf` skin. Search order: `$POT_SKIN`,
/// `~/.config/pot/Default.dsf`, `~/.local/share/pot/skins/Default.dsf`,
/// next to the executable, then `assets/skins/` in a checkout.
pub fn find_default_skin() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("POT_SKIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME") {
        candidates.push(PathBuf::from(cfg).join("pot/Default.dsf"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(&home).join(".config/pot/Default.dsf"));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        candidates.push(PathBuf::from(data).join("pot/skins/Default.dsf"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/share/pot/skins/Default.dsf"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("skins/Default.dsf"));
            candidates.push(dir.join("../share/pot/skins/Default.dsf"));
        }
    }
    candidates.push(PathBuf::from("assets/skins/Default.dsf"));
    candidates.into_iter().find(|p| p.is_file())
}

/// PotMPV's own empty-state mark, drawn by us (no shipped artwork):
/// the PM monogram — P on top, M underneath sharing the stem, a
/// yellow play triangle inside the P bowl — with "PotMPV" underneath,
/// the video area. Same geometry as `assets/logo.svg`.
fn draw_center_logo(frame: &mut [u32], w: usize, h: usize, video: Rect) {
    if video.w < 260 || video.h < 160 {
        return;
    }
    // Our own sexy empty-state background (like the banner): near-black
    // with a soft radial glow behind the mark, edge to edge — no black
    // side margins. Covers the video rect plus the skin's side insets.
    let x0 = 0i32;
    let y0 = video.y;
    let x1 = w as i32;
    let y1 = (video.y + video.h as i32).min(h as i32);
    let cx = w as f32 / 2.0;
    let cy = video.y as f32 + video.h as f32 / 2.0;
    let glow_r = (video.w as f32 * 0.55).max(300.0);
    for y in y0..y1 {
        for x in x0..x1 {
            let dx = (x as f32 - cx) / glow_r;
            let dy = (y as f32 - cy) / (glow_r * 0.72);
            let d = (dx * dx + dy * dy).sqrt();
            let glow = (1.0 - d).clamp(0.0, 1.0);
            let glow = glow * glow * (3.0 - 2.0 * glow);
            let vig = 1.0 - 0.35 * d.clamp(0.0, 1.0);
            let r = ((13.0 + 26.0 * glow) * vig) as u32;
            let g = ((12.0 + 21.0 * glow) * vig) as u32;
            let b = ((16.0 + 30.0 * glow) * vig) as u32;
            frame[y as usize * w + x as usize] = (r << 16) | (g << 8) | b;
        }
    }
    // Mark scales with the window (vector shapes, supersampled), so it
    // stays crisp from a small window to a 4K monitor.
    let mark_h = (video.h as f32 * 0.17).clamp(96.0, 240.0);
    let k = mark_h / 380.0;
    let mark_w = 240.0 * k;
    let px = (mark_h * 0.42).clamp(38.0, 96.0);
    let tw = measure_text("PotMPV", px) as f32;
    let gap = mark_h * 0.18;
    let total = mark_w + gap + tw;
    let mx = cx - total / 2.0;
    let my = cy - mark_h / 2.0;
    const GREY: u32 = 0x0046_464c;
    const TRI_C: u32 = 0x00a8_821f;
    const M_POLY: [(f32, f32); 12] = [
        (0.0, 380.0),
        (0.0, 168.0),
        (55.0, 168.0),
        (120.0, 278.0),
        (185.0, 168.0),
        (240.0, 168.0),
        (240.0, 380.0),
        (185.0, 380.0),
        (185.0, 262.0),
        (120.0, 345.0),
        (55.0, 262.0),
        (55.0, 380.0),
    ];
    // P bowl as smooth curve points (cubic-ish sampled), not a polygon
    // approximation with visible facets.
    let p_out = p_bowl(0.0, 0.0, 235.0, 205.0, 55.0);
    let p_in = p_bowl(55.0, 52.0, 182.0, 153.0, 55.0);
    const TRI: [(f32, f32); 3] = [(76.0, 68.0), (76.0, 138.0), (148.0, 103.0)];
    fill_polygon_aa(frame, w, h, &M_POLY, None, mx, my, k, GREY);
    fill_polygon_aa(frame, w, h, &p_out, Some(&p_in), mx, my, k, GREY);
    fill_polygon_aa(frame, w, h, &TRI, None, mx, my, k, TRI_C);
    draw_ttf(
        frame,
        w,
        h,
        (mx + mark_w + gap) as i32,
        (cy - px * 0.72) as i32,
        (px * 1.5) as i32,
        "PotMPV",
        px,
        GREY,
        false,
    );
}

/// Smooth P-bowl outline in design coordinates: straight stem/top/bottom
/// with a sampled cubic curve on the right side.
fn p_bowl(x: f32, y: f32, right: f32, bottom: f32, stem: f32) -> Vec<(f32, f32)> {
    let mut pts = vec![(x, y), (right - 78.0, y)];
    // Cubic from (right-78,y) to (right-78,bottom), control points bulging right.
    let (ax, ay) = (right - 78.0, y);
    let (bx, by) = (right - 78.0, bottom);
    let (c1x, c1y) = (right + 6.0, y + 4.0);
    let (c2x, c2y) = (right + 6.0, bottom - 4.0);
    for i in 1..=24 {
        let t = i as f32 / 24.0;
        let mt = 1.0 - t;
        let px =
            mt * mt * mt * ax + 3.0 * mt * mt * t * c1x + 3.0 * mt * t * t * c2x + t * t * t * bx;
        let py =
            mt * mt * mt * ay + 3.0 * mt * mt * t * c1y + 3.0 * mt * t * t * c2y + t * t * t * by;
        pts.push((px.min(right), py));
    }
    pts.push((x, bottom));
    let _ = stem;
    pts
}

fn point_in_poly(poly: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Anti-aliased polygon fill: 4x4 supersampling per pixel, coverage
/// blended over the destination. Optional hole polygon. Vector-quality
/// at any scale — no jagged edges on a 4K monitor.
fn fill_polygon_aa(
    frame: &mut [u32],
    w: usize,
    h: usize,
    poly: &[(f32, f32)],
    hole: Option<&[(f32, f32)]>,
    x0: f32,
    y0: f32,
    k: f32,
    color: u32,
) {
    if poly.len() < 3 || k <= 0.0 {
        return;
    }
    let min_x = poly.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    let max_x = poly.iter().map(|p| p.0).fold(f32::MIN, f32::max);
    let min_y = poly.iter().map(|p| p.1).fold(f32::MAX, f32::min);
    let max_y = poly.iter().map(|p| p.1).fold(f32::MIN, f32::max);
    let px0 = ((x0 + min_x * k).floor() as i32).max(0);
    let px1 = ((x0 + max_x * k).ceil() as i32).min(w as i32);
    let py0 = ((y0 + min_y * k).floor() as i32).max(0);
    let py1 = ((y0 + max_y * k).ceil() as i32).min(h as i32);
    const SS: i32 = 4;
    let (sr, sg, sb) = ((color >> 16) & 0xff, (color >> 8) & 0xff, color & 0xff);
    for y in py0..py1 {
        for x in px0..px1 {
            let mut cover = 0u32;
            for sy in 0..SS {
                for sx in 0..SS {
                    let dx = ((x as f32 + (sx as f32 + 0.5) / SS as f32) - x0) / k;
                    let dy = ((y as f32 + (sy as f32 + 0.5) / SS as f32) - y0) / k;
                    if point_in_poly(poly, dx, dy)
                        && !hole.map_or(false, |hp| point_in_poly(hp, dx, dy))
                    {
                        cover += 1;
                    }
                }
            }
            if cover == 0 {
                continue;
            }
            let idx = y as usize * w + x as usize;
            if cover == (SS * SS) as u32 {
                frame[idx] = color;
            } else {
                let a = cover * 255 / (SS * SS) as u32;
                let dst = frame[idx];
                let r = (sr * a + ((dst >> 16) & 0xff) * (255 - a)) / 255;
                let g = (sg * a + ((dst >> 8) & 0xff) * (255 - a)) / 255;
                let b = (sb * a + (dst & 0xff) * (255 - a)) / 255;
                frame[idx] = (r << 16) | (g << 8) | b;
            }
        }
    }
}

/// Thin clean frame around the whole window, like the original.
fn draw_window_frame(frame: &mut [u32], w: usize, h: usize) {
    if w < 4 || h < 4 {
        return;
    }
    const EDGE: u32 = 0x003a_3a3e;
    for x in 0..w {
        frame[x] = EDGE;
        frame[(h - 1) * w + x] = EDGE;
    }
    for y in 0..h {
        frame[y * w] = EDGE;
        frame[y * w + w - 1] = EDGE;
    }
}

/// Crisp vector icons over the skin buttons. The atlas sprites are
/// 13-18px; scaled to button size they go grey and rough, while the
/// original draws sharp white glyphs. These shapes are bold, white
/// and supersampled (fill_polygon_aa), so they stay sharp at any
/// window size / DPI. Speaker icon untouched (already clean).
fn draw_crisp_icons(frame: &mut [u32], w: usize, h: usize, skin: &pot_skin::SkinRenderer) {
    for btn in skin.buttons() {
        let kind = match btn.cmd.as_str() {
            "CMD_MEDIA_PLAY" => 0,
            "CMD_MEDIA_PAUSE" => 1,
            "CMD_MEDIA_CLOSE" => 2,
            "ID_PROCESS_PREV" => 3,
            "ID_PROCESS_NEXT" => 4,
            "ID_BASE_OPEN" => 5,
            "CMD_ATTACH_WINDOW_OPEN" | "CMD_ATTACH_WINDOW_CLOSE" => 6,
            "CMD_MIN_WINDOW" => 7,
            "CMD_MAX_WINDOW" | "CMD_RESTORE_WINDOW" => 8,
            "CMD_FULL_WINDOW" => 9,
            "ID_APP_EXIT" => 10,
            "ID_ETC_NEXTONTOP" => continue,
            _ => continue,
        };
        if kind >= 7 {
            continue; // title cluster drawn cleanly below
        }
        let r = btn.rect;
        if r.w < 12 || r.h < 12 {
            continue;
        }
        // Clear the sprite, keeping the 1px button border/divider.
        // Background sampled from just inside the button corner so it
        // matches the bar (and hover state) exactly.
        let sx = (r.x + 2).clamp(0, w as i32 - 1) as usize;
        let sy = (r.y + 2).clamp(0, h as i32 - 1) as usize;
        let bg = frame[sy * w + sx];
        // Window-control hit rects are just the tiny icon area, not
        // the full button; clear a button-sized patch around them.
        let (clear_w, clear_h) = if kind >= 7 {
            (36i32, 30i32)
        } else {
            (r.w as i32 - 2, r.h as i32 - 2)
        };
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: r.x + r.w as i32 / 2 - clear_w / 2,
                y: r.y + r.h as i32 / 2 - clear_h / 2,
                w: clear_w.max(1) as u32,
                h: clear_h.max(1) as u32,
            },
            bg,
        );
        let color = if btn.hovered {
            0x00ff_d23e
        } else {
            0x00f4_f4f4
        };
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0;
        // Glyph box: transport icons ~46% of button height like the
        // original, window controls a touch smaller.
        let glyph = if kind >= 7 {
            (r.h as f32 * 1.2).clamp(17.0, 22.0)
        } else {
            r.h as f32 * 0.46
        };
        let s = glyph / 24.0;
        let ox = cx - 12.0 * s;
        let oy = cy - 12.0 * s;
        let mut poly = |pts: &[(f32, f32)]| {
            fill_polygon_aa(frame, w, h, pts, None, ox, oy, s, color);
        };
        match kind {
            0 => poly(&[(7.0, 4.5), (7.0, 19.5), (20.0, 12.0)]),
            1 => {
                poly(&[(5.5, 4.5), (10.0, 4.5), (10.0, 19.5), (5.5, 19.5)]);
                poly(&[(14.0, 4.5), (18.5, 4.5), (18.5, 19.5), (14.0, 19.5)]);
            }
            2 => poly(&[(5.5, 5.5), (18.5, 5.5), (18.5, 18.5), (5.5, 18.5)]),
            3 => {
                poly(&[(4.5, 4.5), (8.0, 4.5), (8.0, 19.5), (4.5, 19.5)]);
                poly(&[(20.0, 4.5), (20.0, 19.5), (9.5, 12.0)]);
            }
            4 => {
                poly(&[(16.0, 4.5), (19.5, 4.5), (19.5, 19.5), (16.0, 19.5)]);
                poly(&[(4.0, 4.5), (4.0, 19.5), (14.5, 12.0)]);
            }
            5 => {
                poly(&[(12.0, 4.0), (20.5, 15.0), (3.5, 15.0)]);
                poly(&[(3.5, 17.5), (20.5, 17.5), (20.5, 20.5), (3.5, 20.5)]);
            }
            6 => {
                for i in 0..3 {
                    let yy = 5.5 + i as f32 * 5.5;
                    poly(&[(3.5, yy), (20.5, yy), (20.5, yy + 2.8), (3.5, yy + 2.8)]);
                }
            }
            7 => poly(&[(4.0, 10.8), (20.0, 10.8), (20.0, 13.6), (4.0, 13.6)]),
            8 => {
                poly(&[(4.5, 4.5), (19.5, 4.5), (19.5, 7.3), (4.5, 7.3)]);
                poly(&[(4.5, 16.7), (19.5, 16.7), (19.5, 19.5), (4.5, 19.5)]);
                poly(&[(4.5, 4.5), (7.3, 4.5), (7.3, 19.5), (4.5, 19.5)]);
                poly(&[(16.7, 4.5), (19.5, 4.5), (19.5, 19.5), (16.7, 19.5)]);
            }
            9 => {
                for (fx, fy) in [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    let bx = 3.5 + fx * 10.5;
                    let by = 3.5 + fy * 10.5;
                    poly(&[
                        (bx, by),
                        (bx + 6.5, by),
                        (bx + 6.5, by + 2.8),
                        (bx, by + 2.8),
                    ]);
                    poly(&[
                        (bx + fx * 3.7, by),
                        (bx + fx * 3.7 + 2.8, by),
                        (bx + fx * 3.7 + 2.8, by + 6.5),
                        (bx + fx * 3.7, by + 6.5),
                    ]);
                }
            }
            10 => {
                poly(&[(4.8, 7.2), (7.2, 4.8), (19.2, 16.8), (16.8, 19.2)]);
                poly(&[(16.8, 4.8), (19.2, 7.2), (7.2, 19.2), (4.8, 16.8)]);
            }
            _ => {
                poly(&[
                    (9.5, 3.0),
                    (14.5, 3.0),
                    (14.5, 9.5),
                    (18.0, 14.0),
                    (6.0, 14.0),
                    (9.5, 9.5),
                ]);
                poly(&[(10.8, 14.0), (13.2, 14.0), (13.2, 21.5), (10.8, 21.5)]);
            }
        }
    }
    draw_title_cluster(frame, w, h, skin);
}

/// Four even title-bar cells (min/max/full/close), pin removed.
/// The skin slots left crooked dividers and uneven gaps; this redraws
/// the whole cluster: flat background, one straight divider, equal
/// 38px cells, glyphs centred on one axis, crisp white / yellow hover.
fn draw_title_cluster(frame: &mut [u32], w: usize, h: usize, skin: &pot_skin::SkinRenderer) {
    let bar_h = skin.video_rect().y;
    if bar_h < 24 || w < 320 {
        return;
    }
    let bg = frame
        .get((bar_h / 2) as usize * w + w / 2)
        .copied()
        .unwrap_or(0x0022_2222)
        & 0x00ff_ffff;
    let x0 = w as i32 - 152;
    fill_rect(
        frame,
        w,
        h,
        Rect {
            x: x0,
            y: 0,
            w: 152,
            h: bar_h as u32,
        },
        bg,
    );
    // One straight divider, inset like the original.
    fill_rect(
        frame,
        w,
        h,
        Rect {
            x: x0,
            y: 4,
            w: 1,
            h: (bar_h - 8) as u32,
        },
        0x000d_0d0d,
    );
    let hovered: Vec<String> = skin
        .buttons()
        .into_iter()
        .filter(|b| b.hovered)
        .map(|b| b.cmd)
        .collect();
    let cmds = [
        "CMD_MIN_WINDOW",
        "CMD_MAX_WINDOW",
        "CMD_FULL_WINDOW",
        "ID_APP_EXIT",
    ];
    for (i, cmd) in cmds.iter().enumerate() {
        let cx = x0 as f32 + 38.0 * i as f32 + 19.0;
        let cy = bar_h as f32 / 2.0;
        let color = if hovered.iter().any(|c| c == cmd) {
            0x00ff_d23e
        } else {
            0x00f4_f4f4
        };
        let glyph = 15.0f32;
        let sc = glyph / 24.0;
        let ox = cx - 12.0 * sc;
        let oy = cy - 12.0 * sc;
        let mut poly =
            |pts: &[(f32, f32)]| fill_polygon_aa(frame, w, h, pts, None, ox, oy, sc, color);
        match i {
            0 => poly(&[(4.0, 10.8), (20.0, 10.8), (20.0, 13.6), (4.0, 13.6)]),
            1 => {
                poly(&[(4.5, 4.5), (19.5, 4.5), (19.5, 7.3), (4.5, 7.3)]);
                poly(&[(4.5, 16.7), (19.5, 16.7), (19.5, 19.5), (4.5, 19.5)]);
                poly(&[(4.5, 4.5), (7.3, 4.5), (7.3, 19.5), (4.5, 19.5)]);
                poly(&[(16.7, 4.5), (19.5, 4.5), (19.5, 19.5), (16.7, 19.5)]);
            }
            2 => {
                for (fx, fy) in [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    let bx = 3.5 + fx * 10.5;
                    let by = 3.5 + fy * 10.5;
                    poly(&[
                        (bx, by),
                        (bx + 6.5, by),
                        (bx + 6.5, by + 2.8),
                        (bx, by + 2.8),
                    ]);
                    poly(&[
                        (bx + fx * 3.7, by),
                        (bx + fx * 3.7 + 2.8, by),
                        (bx + fx * 3.7 + 2.8, by + 6.5),
                        (bx + fx * 3.7, by + 6.5),
                    ]);
                }
            }
            _ => {
                poly(&[(4.8, 7.2), (7.2, 4.8), (19.2, 16.8), (16.8, 19.2)]);
                poly(&[(16.8, 4.8), (19.2, 7.2), (7.2, 19.2), (4.8, 16.8)]);
            }
        }
    }
}

pub struct Overlay<'a> {
    pub position_ms: u64,
    pub duration_ms: u64,
    pub speed: f64,
    pub title: &'a str,
    pub show_title: bool,
    /// The skin's own time labels are filled in, so skip the floating
    /// readout (PotMPV writes time into its control bar, not on video).
    pub show_time: bool,
    pub toast: Option<&'a str>,
    pub video: Rect,
}

pub fn draw_overlay(frame: &mut [u32], width: u32, height: u32, o: &Overlay<'_>) {
    let w = width as usize;
    let h = height as usize;
    if o.video.y >= 24 && !o.title.is_empty() {
        // Skinned window: PotMPV keeps the file name in its own title
        // bar, between the logo/menu on the left and the window buttons.
        let bar_h = o.video.y;
        let right_reserve = 150.min(width / 3);
        let avail = width.saturating_sub(106 + right_reserve).max(8) as f32;
        let px = (bar_h as f32 * 0.52).clamp(14.0, 18.0);
        let text = ellipsize(o.title, px, avail);
        draw_ttf(
            frame,
            w,
            h,
            106,
            0,
            bar_h as i32,
            &text,
            px,
            0x00dcdcdc,
            true,
        );
    } else if o.show_title && !o.title.is_empty() {
        let px = 18.0;
        let text_w = (measure_text(o.title, px) + 22.0).min(width.saturating_sub(24) as f32) as u32;
        fill_rect_alpha(
            frame,
            w,
            h,
            Rect {
                x: o.video.x + 8,
                y: o.video.y + 8,
                w: text_w,
                h: 34,
            },
            0x000000,
            170,
        );
        draw_ttf(
            frame,
            w,
            h,
            o.video.x + 18,
            o.video.y + 8,
            34,
            o.title,
            px,
            0x00f2f2f2,
            true,
        );
    }

    // Time/speed readout, right-aligned above the control bar like the
    // PotMPV default skin. No box: a shadow keeps it legible on video.
    let time = format!(
        "{} / {}{}",
        format_time(o.position_ms),
        format_time(o.duration_ms),
        if (o.speed - 1.0).abs() > 0.01 {
            format!("   {:.2}x", o.speed)
        } else {
            String::new()
        }
    );
    let time_px = 16.0;
    let tw = measure_text(&time, time_px).ceil() as i32;
    let tx = (o.video.x + o.video.w as i32 - tw - 12).max(o.video.x + 4);
    let ty = (o.video.y + o.video.h as i32 - 24).max(o.video.y + 2);
    if o.show_time {
        draw_ttf(frame, w, h, tx, ty, 22, &time, time_px, 0x00e8e8e8, true);
    }

    if let Some(toast) = o.toast {
        let px = 18.0;
        let tw = (measure_text(toast, px) + 30.0).min(width.saturating_sub(20) as f32) as u32;
        let x = (width as i32 - tw as i32) / 2;
        let y = o.video.y + 28;
        fill_rect_alpha(frame, w, h, Rect { x, y, w: tw, h: 44 }, 0x000000, 190);
        fill_rect(frame, w, h, Rect { x, y, w: tw, h: 2 }, 0x004fa3ff);
        let text = ellipsize(toast, px, tw.saturating_sub(26) as f32);
        draw_ttf(frame, w, h, x + 14, y + 2, 40, &text, px, 0x00ffffff, true);
    }
}

// ---------------------------------------------------------------------------
// Text: system TrueType font, with the 8x8 bitmap font as a last resort.
// ---------------------------------------------------------------------------

fn system_font() -> Option<&'static FontVec> {
    static FONT: OnceLock<Option<FontVec>> = OnceLock::new();
    FONT.get_or_init(|| {
        const CANDIDATES: &[&str] = &[
            // Vazirmatn carries Persian glyphs *and* Arabic presentation
            // forms, which `text::visual_text` uses for shaping.
            "/usr/share/fonts/truetype/vazirmatn/Vazirmatn-Medium.ttf",
            "/usr/share/fonts/truetype/vazirmatn/Vazirmatn-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        ];
        for path in CANDIDATES {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(font) = FontVec::try_from_vec(bytes) {
                    return Some(font);
                }
            }
        }
        None
    })
    .as_ref()
}

/// Latin/digit font: Vazirmatn's Latin glyphs have a small x-height and
/// look tiny next to the original's Segoe UI, so Latin runs use Noto Sans
/// (similar metrics to Segoe) while Persian/Arabic stays on Vazirmatn.
fn latin_font() -> Option<&'static FontVec> {
    static FONT: OnceLock<Option<FontVec>> = OnceLock::new();
    FONT.get_or_init(|| {
        const CANDIDATES: &[&str] = &[
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        for path in CANDIDATES {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(font) = FontVec::try_from_vec(bytes) {
                    return Some(font);
                }
            }
        }
        None
    })
    .as_ref()
}

fn is_rtl_glyph(ch: char) -> bool {
    matches!(ch,
        '\u{0590}'..='\u{08FF}' | '\u{FB50}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}')
}

/// The font that should draw `ch`: Vazirmatn for RTL, Noto Sans for Latin.
fn font_for<'a>(ch: char, rtl_font: &'a FontVec) -> &'a FontVec {
    if is_rtl_glyph(ch) {
        rtl_font
    } else {
        latin_font().unwrap_or(rtl_font)
    }
}

/// Width in pixels of `text` at `px` size.
pub(crate) fn measure_text(text: &str, px: f32) -> f32 {
    let shaped = visual_text(text);
    match system_font() {
        Some(font) => shaped
            .chars()
            .map(|c| {
                let f = font_for(c, font);
                f.as_scaled(PxScale::from(px)).h_advance(f.glyph_id(c))
            })
            .sum(),
        None => shaped.chars().count() as f32 * 8.0 * (px / 8.0).max(1.0),
    }
}

/// Truncate with an ellipsis so the result fits in `max_width` pixels.
pub(crate) fn ellipsize(text: &str, px: f32, max_width: f32) -> String {
    if measure_text(text, px) <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    while end > 0 {
        let candidate: String = chars[..end].iter().collect::<String>() + "...";
        if measure_text(&candidate, px) <= max_width {
            return candidate;
        }
        end -= 1;
    }
    "...".to_string()
}

/// Draw text with its top-left at (x, top) inside a box `box_h` pixels high.
/// Uses the system TTF; falls back to the skin's bitmap font on a machine
/// without any TrueType font installed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_ttf(
    frame: &mut [u32],
    w: usize,
    h: usize,
    x: i32,
    top: i32,
    box_h: i32,
    text: &str,
    px: f32,
    color: u32,
    shadow: bool,
) {
    let Some(font) = system_font() else {
        let scale = ((px / 8.0).round() as u32).max(1);
        let y = top + ((box_h - (8 * scale) as i32) / 2).max(0);
        draw_text_shadow(frame, w, h, x, y, text, scale, color);
        return;
    };
    let shaped = visual_text(text);
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let line_h = scaled.ascent() - scaled.descent();
    let baseline = top as f32 + (box_h as f32 - line_h) / 2.0 + scaled.ascent();
    if shadow {
        draw_run(
            frame,
            w,
            h,
            font,
            scale,
            &shaped,
            x as f32 + 1.0,
            baseline + 1.0,
            0x000000,
            3,
            4,
        );
    }
    draw_run(
        frame, w, h, font, scale, &shaped, x as f32, baseline, color, 4, 4,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_run(
    frame: &mut [u32],
    w: usize,
    h: usize,
    font: &FontVec,
    scale: PxScale,
    text: &str,
    x: f32,
    baseline: f32,
    color: u32,
    alpha_num: u32,
    alpha_den: u32,
) {
    // Glyphs are rasterized once and cached: outlining every glyph on every
    // frame was the main reason menus and hover felt rough. The caret is
    // snapped to whole pixels so cached bitmaps stay crisp (no subpixel
    // shimmer while the pointer moves).
    let mut caret = x;
    for ch in text.chars() {
        let glyph_font = font_for(ch, font);
        let id = glyph_font.glyph_id(ch);
        if ch != ' ' {
            let glyph = cached_glyph(glyph_font, scale, ch);
            let origin_x = caret.round() as i32 + glyph.left;
            let origin_y = baseline.round() as i32 + glyph.top;
            for gy in 0..glyph.height {
                let py = origin_y + gy as i32;
                if py < 0 || py as usize >= h {
                    continue;
                }
                let row = gy * glyph.width;
                for gx in 0..glyph.width {
                    let coverage = glyph.alpha[row + gx];
                    if coverage == 0 {
                        continue;
                    }
                    let px = origin_x + gx as i32;
                    if px < 0 || px as usize >= w {
                        continue;
                    }
                    let a = coverage as u32 * alpha_num / alpha_den;
                    blend(frame, py as usize * w + px as usize, color, a);
                }
            }
        }
        caret += glyph_font.as_scaled(scale).h_advance(id);
    }
}

/// One rasterized glyph: alpha coverage plus its offset from the caret
/// origin on the baseline.
struct GlyphBitmap {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    alpha: Vec<u8>,
}

fn cached_glyph(font: &FontVec, scale: PxScale, ch: char) -> std::rc::Rc<GlyphBitmap> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<(char, u32, bool), std::rc::Rc<GlyphBitmap>>> =
            RefCell::new(HashMap::new());
    }
    // Quarter-pixel size buckets: sizes in this UI are stable, so the cache
    // stays small (a few hundred glyphs) while covering every label.
    let key = (ch, (scale.x * 4.0).round() as u32, is_rtl_glyph(ch));
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return hit.clone();
        }
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(0.0, 0.0));
        let bitmap = match font.outline_glyph(glyph) {
            Some(outlined) => {
                let bounds = outlined.px_bounds();
                let width = (bounds.max.x - bounds.min.x).ceil().max(0.0) as usize;
                let height = (bounds.max.y - bounds.min.y).ceil().max(0.0) as usize;
                let mut alpha = vec![0u8; width * height];
                outlined.draw(|gx, gy, coverage| {
                    let (gx, gy) = (gx as usize, gy as usize);
                    if gx < width && gy < height {
                        alpha[gy * width + gx] = (coverage * 255.0) as u8;
                    }
                });
                GlyphBitmap {
                    left: bounds.min.x.floor() as i32,
                    top: bounds.min.y.floor() as i32,
                    width,
                    height,
                    alpha,
                }
            }
            None => GlyphBitmap {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                alpha: Vec::new(),
            },
        };
        let bitmap = std::rc::Rc::new(bitmap);
        cache.borrow_mut().insert(key, bitmap.clone());
        bitmap
    })
}

fn blend(frame: &mut [u32], idx: usize, color: u32, alpha: u32) {
    if alpha == 0 {
        return;
    }
    if alpha >= 255 {
        frame[idx] = color;
        return;
    }
    let dst = frame[idx];
    let a = alpha;
    let inv = 255 - a;
    let r = (((color >> 16) & 0xff) * a + ((dst >> 16) & 0xff) * inv) / 255;
    let g = (((color >> 8) & 0xff) * a + ((dst >> 8) & 0xff) * inv) / 255;
    let b = ((color & 0xff) * a + (dst & 0xff) * inv) / 255;
    frame[idx] = (r << 16) | (g << 8) | b;
}

pub fn format_time(ms: u64) -> String {
    let total = ms / 1000;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    // Original always shows the full 00:00:17 / 00:21:46 form.
    format!("{h:02}:{m:02}:{s:02}")
}

/// Compact codec name for the skin's codec box (PotMPV shows a short
/// fourcc-like token there, not the full FFmpeg codec description).
fn fourcc(codec: &str) -> String {
    let token = codec
        .split(|c: char| c.is_whitespace() || c == '(' || c == ',' || c == '/')
        .next()
        .unwrap_or("")
        .replace('.', "")
        .to_ascii_uppercase();
    match token.as_str() {
        "MPEG2VIDEO" => "MPEG2".into(),
        "MPEG4" => "MPEG4".into(),
        "EAC3" => "E-AC3".into(),
        "H264" | "AVC1" => "AVC1".into(),
        "HEVC" | "H265" | "HVC1" => "HVC1".into(),
        "AAC" => "AAC".into(),
        "MP3" => "MP3".into(),
        "FLAC" => "FLAC".into(),
        "OPUS" => "Opus".into(),
        "VORBIS" => "Vorbis".into(),
        "AC3" => "AC3".into(),
        "DTS" => "DTS".into(),
        "AV1" | "DAV1D" | "LIBAOM-AV1" | "LIBDAV1D" => "AV1".into(),
        "VP9" => "VP9".into(),
        "PCM_S16LE" | "PCM_S24LE" => "PCM".into(),
        other => other.to_string(),
    }
}

/// Translate a skin `CmdID` to a player command. Unknown IDs are ignored so
/// a newer skin cannot break playback.
pub fn skin_command(cmd: &str) -> Option<pot_core::commands::Command> {
    use pot_core::commands::Command;
    Some(match cmd {
        "CMD_MEDIA_PLAY" | "CMD_MEDIA_PAUSE" => Command::TogglePlay,
        "ID_BASE_OPEN" => Command::Open,
        // In the skin, CMD_MEDIA_CLOSE is the *stop* button next to play and
        // pause (BottomVideo.txt). Only ID_APP_EXIT (title-bar X) quits.
        "CMD_MEDIA_CLOSE" | "CMD_STOP" => Command::SeekAbsolute { ms: 0 },
        "ID_APP_EXIT" => Command::Exit,
        "ID_ETC_NEXTONTOP" => Command::Unknown("TOGGLE_ON_TOP".into()),
        "ID_PLAYBACK_5SEC_BACK" => Command::SeekRelative { delta_ms: -5_000 },
        "ID_PLAYBACK_5SEC_FORW" => Command::SeekRelative { delta_ms: 5_000 },
        "ID_PROCESS_PREV" => Command::Previous,
        "ID_PROCESS_NEXT" => Command::Next,
        "ID_AUDIO_MUTE" => Command::ToggleMute,
        "CMD_FULL_WINDOW" => Command::ToggleFullscreen,
        "CMD_TOGGLE_MAX" => Command::Maximize,
        "CMD_MAX_WINDOW" => Command::Maximize,
        "CMD_RESTORE_WINDOW" => Command::Restore,
        "CMD_MIN_WINDOW" => Command::Minimize,
        "CMD_POPUPMENU_STREAM_SELECT" => Command::ToggleSubtitle,
        // Playlist / attached-window list buttons (bottom-right hamburger
        // and the small list icon). These were unmapped, so the buttons
        // looked alive but did nothing.
        "ID_PLAYLIST_WINDOW"
        | "CMD_ATTACH_WINDOW_OPEN"
        | "CMD_ATTACH_WINDOW_CLOSE"
        | "CMD_ATTACH_PLAYLIST"
        | "CMD_USE_EXPLORER" => Command::TogglePlaylist,
        "ID_CLOSED_CAPTION" => Command::ToggleSubtitle,
        "CMD_POPUPMENU_VOD_QUALITY" => Command::Unknown("CMD_QUALITY".into()),
        _ => return None,
    })
}

/// Handle one mouse event; returns a command to execute.
pub fn mouse_command(
    ui: &Ui,
    kind: MouseKind,
    x: f64,
    y: f64,
    duration_ms: u64,
    volume: i32,
) -> Option<pot_core::commands::Command> {
    use pot_core::commands::Command;
    match kind {
        MouseKind::LeftDown => match ui.hit(x, y)? {
            SkinHit::Command(cmd) => skin_command(&cmd),
            SkinHit::Seek(frac) => Some(Command::SeekAbsolute {
                ms: (frac as f64 * duration_ms.max(1) as f64) as u64,
            }),
            SkinHit::Volume(frac) => Some(Command::SetVolume {
                percent: (frac * 100.0).round() as i32,
            }),
        },
        MouseKind::Wheel(delta) => {
            if delta > 0.0 {
                Some(Command::VolumeUp)
            } else if delta < 0.0 {
                Some(Command::VolumeDown)
            } else {
                None
            }
        }
        _ => {
            let _ = volume;
            None
        }
    }
}

#[cfg(test)]
mod panel_tests {
    use super::*;
    #[test]
    fn downloads_and_telegram_panels_render_and_hit() {
        let mut ui = Ui::new(None, None, 1280, 720);
        ui.open_downloads_panel();
        ui.panel_input_set("https://t.me/example/1");
        let (pixels, rect) = ui.panel_pixels().expect("downloads panel");
        assert_eq!(pixels.len(), (rect.w * rect.h) as usize);
        assert_eq!(
            ui.panel_hit((rect.x + rect.w as i32 - 70) as f64, (rect.y + 120) as f64),
            Some(PanelHit::Primary)
        );
        ui.open_telegram_panel(TelegramStage::Qr, "");
        ui.set_telegram_qr("tg://login?token=test");
        let (pixels, rect) = ui.panel_pixels().expect("telegram panel");
        assert!(pixels.iter().any(|&px| px == 0x00ff_ffff));
        assert_eq!(
            ui.panel_hit((rect.x + 20) as f64, (rect.y + 20) as f64),
            Some(PanelHit::Consumed)
        );
    }
}
