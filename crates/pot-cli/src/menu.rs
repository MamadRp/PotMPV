//! Main menu (the logo/right-click drop-down) with PotMPV-style submenus.
//!
//! libmpv's video is a native X11 child window, so a menu painted into the
//! skin frame would be hidden behind it. The menu is therefore rendered into
//! a small input-transparent overlay window raised above the video surface.
//! The same pixels are also composed into the normal frame so snapshots and
//! screen recordings show it.
//!
//! Submenus (audio/subtitle tracks, chapters, speed, recent files,
//! bookmarks, settings) replace the entry list in place, with a Back row;
//! the data comes from libmpv properties and the MediaDB at open time, so
//! labels always show the real track names and the current selection.

use std::time::{Duration, Instant};

use pot_skin::Rect;

use crate::ui::{draw_ttf, measure_text};

const BG_TOP: u32 = 0x00444444;
const BG_BOTTOM: u32 = 0x00404040;
const BORDER: u32 = 0x00555555;
const INNER_BORDER: u32 = 0x00141414;
const TEXT: u32 = 0x00cccccc;
const HOVER: u32 = 0x00111111;
const ACCENT: u32 = 0x00fae100;
const DIM_SC: u32 = 0x009a9a9a;

/// One selectable row in a submenu (a track, a chapter, ...).
#[derive(Debug, Clone, Default)]
pub struct MenuChoice {
    pub label: String,
    /// mpv track id / chapter index, depending on the submenu.
    pub id: i64,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    OpenFile,
    OpenUrl,
    ShowDownloads,
    TogglePlaylist,
    PlayPause,
    Stop,
    Previous,
    Next,
    ShowAudio,
    ShowSubtitle,
    ShowChapters,
    ShowSpeed,
    ShowRecent,
    ShowBookmarks,
    ShowSettings,
    ShowOpen,
    ShowTools,
    ShowAlbum,
    ShowPlayback,
    ShowVideo,
    ShowFilters,
    /// (kind 0=brightness 1=contrast 2=saturation 3=gamma 4=hue, delta)
    AdjustFilter(u8, i32),
    ResetFilters,
    ShowAbout,
    ShowInfo,
    ShowMisc,
    Back,
    SelectAudio(i64),
    SelectSubtitle(Option<i64>),
    LoadSubtitle,
    Chapter(i64),
    /// Speed in hundredths (150 = 1.50x) so the action stays `Eq`.
    SetSpeed(i32),
    Recent(usize),
    BookmarkSeek(u64),
    AddBookmark,
    CycleAspect,
    CycleRepeat,
    ToggleShuffle,
    CycleCache,
    CycleRotate,
    ToggleDeinterlace,
    SubDelay(i64),
    AudioDelay(i64),
    SubDelayReset,
    AudioDelayReset,
    ResetBothSync,
    ShowSubtitleStyle,
    CycleSubColor,
    CycleSubBorderColor,
    SubFontSize(i32),
    /// Border thickness step in tenths.
    SubBorder(i32),
    CycleSubStyle,
    /// Shadow offset step in tenths.
    SubShadow(i32),
    CycleSubBack,
    ToggleNormalize,
    /// Window size percent of video (50/100/150/200), 0 = fit screen.
    WindowSize(u32),
    ToggleAutoResize,
    TogglePasteToPlay,
    AlwaysOnTop,
    Fullscreen,
    Screenshot,
    Exit,
}

#[derive(Debug, Clone)]
struct Entry {
    label: String,
    action: MenuAction,
    divider_before: bool,
    shortcut: Option<&'static str>,
}

#[derive(Debug, Clone, Default)]
pub struct MenuState {
    /// False in the idle (no media) window: playback rows are omitted.
    pub has_media: bool,
    pub playing: bool,
    pub playlist_open: bool,
    pub speed: f64,
    pub aspect: &'static str,
    pub repeat: &'static str,
    pub on_top: bool,
    pub shuffle: bool,
    pub cache_secs: u32,
    pub rotate: u32,
    pub deinterlace: bool,
    pub sub_delay_ms: i64,
    pub audio_delay_ms: i64,
    pub sub_color: String,
    pub sub_font_size: u32,
    pub sub_border_size: f32,
    pub sub_border_color: String,
    pub sub_border_style: String,
    pub sub_shadow_offset: f32,
    pub sub_back_color: String,
    pub audio_normalize: bool,
    /// brightness/contrast/saturation/gamma/hue, -100..=100
    pub filters: [i32; 5],
    pub auto_resize_window: bool,
    pub paste_to_play: bool,
    pub audio_tracks: Vec<MenuChoice>,
    pub sub_tracks: Vec<MenuChoice>,
    pub chapters: Vec<MenuChoice>,
    pub recent: Vec<String>,
    /// (position_ms, label)
    pub bookmarks: Vec<(u64, String)>,
}

#[derive(Debug, Default)]
pub struct Menu {
    open: bool,
    rect: Rect,
    entries: Vec<Entry>,
    /// Cascading submenu beside the parent, like the original: the
    /// parent stays visible and the submenu opens flush against it.
    submenu_entries: Vec<Entry>,
    submenu_rect: Option<Rect>,
    submenu_action: Option<MenuAction>,
    submenu_pixels: Vec<u32>,
    /// (is_submenu, row index)
    hover: Option<(bool, usize)>,
    /// Parent row that opened the submenu; stays highlighted while the
    /// pointer is inside the submenu, like the original.
    hover_parent: Option<usize>,
    pixels: Vec<u32>,
    /// Cached no-hover renders; hover only repaints one row over a copy
    /// instead of re-laying-out every label on each mouse move.
    base_pixels: Vec<u32>,
    submenu_base_pixels: Vec<u32>,
    /// Hover-intent: submenu opens after a short dwell, like the
    /// original, so sweeping across rows doesn't flash submenus.
    pending_submenu: Option<(MenuAction, Instant)>,
    pending_close: Option<Instant>,
    submenu_opened_at: Option<Instant>,
    scale: f32,
    state: MenuState,
    anchor: (f64, f64, u32, u32),
}

impl Menu {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn close(&mut self) {
        self.open = false;
        self.pending_submenu = None;
        self.pending_close = None;
        self.base_pixels.clear();
        self.submenu_base_pixels.clear();
        self.hover = None;
        self.hover_parent = None;
        self.submenu_rect = None;
        self.submenu_action = None;
        self.submenu_entries.clear();
    }

    pub fn submenu(&self) -> Option<(&[u32], Rect)> {
        self.submenu_rect.map(|rect| {
            // 110ms slide-in from the parent edge.
            let t = self
                .submenu_opened_at
                .map(|at| (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0))
                .unwrap_or(1.0);
            let ease = 1.0 - (1.0 - t) * (1.0 - t);
            let dir = if rect.x >= self.rect.x { -1 } else { 1 };
            let off = ((1.0 - ease) * 14.0) as i32 * dir;
            (
                self.submenu_pixels.as_slice(),
                Rect {
                    x: rect.x + off,
                    ..rect
                },
            )
        })
    }

    pub fn animating(&self) -> bool {
        self.pending_submenu.is_some()
            || self.pending_close.is_some()
            || self
                .submenu_opened_at
                .map(|at| at.elapsed() < Duration::from_millis(120))
                .unwrap_or(false)
    }

    /// Drive hover-intent timers; returns true when pixels changed.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        if let Some((action, at)) = self.pending_submenu {
            if now >= at {
                self.pending_submenu = None;
                self.navigate(action);
                return true;
            }
        }
        if let Some(at) = self.pending_close {
            if now >= at {
                self.pending_close = None;
                self.submenu_rect = None;
                self.submenu_action = None;
                self.submenu_entries.clear();
                self.submenu_base_pixels.clear();
                self.render();
                return true;
            }
        }
        self.animating()
    }

    pub fn open_at(
        &mut self,
        x: f64,
        y: f64,
        window_w: u32,
        window_h: u32,
        scale: f32,
        state: MenuState,
    ) {
        self.scale = scale.clamp(0.5, 3.0);
        self.anchor = (x, y, window_w, window_h);
        self.state = state;
        self.entries = build_main(&self.state);
        self.submenu_rect = None;
        self.submenu_action = None;
        self.submenu_entries.clear();
        self.layout();
    }

    /// Swap the entry list for a submenu (or back to the main menu).
    /// Returns true when the action was a navigation action the menu
    /// handled itself; the caller then keeps the menu open.
    pub fn navigate(&mut self, action: MenuAction) -> bool {
        let entries = match action {
            MenuAction::Back => build_main(&self.state),
            MenuAction::ShowAudio => {
                let mut rows = build_choice_rows(
                    &self.state.audio_tracks,
                    |id| MenuAction::SelectAudio(id.unwrap_or(0)),
                    self.max_rows().saturating_sub(6),
                );
                if self.state.audio_tracks.is_empty() {
                    rows.push(entry(
                        "    (no audio tracks)".into(),
                        MenuAction::Back,
                        false,
                    ));
                }
                rows.push(entry_sc(
                    &format!("Audio Sync: {:+} ms  (+100)", self.state.audio_delay_ms),
                    MenuAction::AudioDelay(100),
                    true,
                    "Shift+.",
                ));
                rows.push(entry_sc(
                    &format!("Audio Sync: {:+} ms  (-100)", self.state.audio_delay_ms),
                    MenuAction::AudioDelay(-100),
                    false,
                    "Shift+,",
                ));
                rows.push(entry_sc(
                    "Default Audio Sync",
                    MenuAction::AudioDelayReset,
                    false,
                    "Shift+/",
                ));
                rows.push(entry(
                    format!(
                        "Normalize Volume: {}",
                        if self.state.audio_normalize {
                            "on"
                        } else {
                            "off"
                        }
                    ),
                    MenuAction::ToggleNormalize,
                    true,
                ));
                with_back(rows)
            }
            MenuAction::ShowSubtitle => {
                let mut rows = vec![Entry {
                    label: "    Off".into(),
                    action: MenuAction::SelectSubtitle(None),
                    divider_before: false,
                    shortcut: None,
                }];
                rows.extend(build_choice_rows(
                    &self.state.sub_tracks,
                    MenuAction::SelectSubtitle,
                    self.max_rows().saturating_sub(2),
                ));
                if self.state.sub_tracks.is_empty() {
                    rows.push(Entry {
                        label: "    (no subtitle tracks)".into(),
                        action: MenuAction::Back,
                        divider_before: false,
                        shortcut: None,
                    });
                }
                rows.push(Entry {
                    label: "Load subtitle file...".into(),
                    action: MenuAction::LoadSubtitle,
                    divider_before: true,
                    shortcut: None,
                });
                rows.push(entry_sc(
                    &format!("Subtitle Sync: {:+} ms  (+100)", self.state.sub_delay_ms),
                    MenuAction::SubDelay(100),
                    true,
                    ".",
                ));
                rows.push(entry_sc(
                    &format!("Subtitle Sync: {:+} ms  (-100)", self.state.sub_delay_ms),
                    MenuAction::SubDelay(-100),
                    false,
                    ",",
                ));
                rows.push(entry_sc(
                    "Default Subtitle Sync",
                    MenuAction::SubDelayReset,
                    false,
                    "/",
                ));
                rows.push(entry(
                    "Subtitle Style  \u{203a}".into(),
                    MenuAction::ShowSubtitleStyle,
                    true,
                ));
                with_back(rows)
            }
            MenuAction::ShowSubtitleStyle => {
                let s = &self.state;
                with_back(vec![
                    entry(
                        format!("Text Colour: {}", colour_name(&s.sub_color)),
                        MenuAction::CycleSubColor,
                        false,
                    ),
                    entry(
                        format!("Font Size: {}  (+)", s.sub_font_size),
                        MenuAction::SubFontSize(5),
                        false,
                    ),
                    entry(
                        format!("Font Size: {}  (-)", s.sub_font_size),
                        MenuAction::SubFontSize(-5),
                        false,
                    ),
                    entry(
                        format!("Outline: {:.1}  (+)", s.sub_border_size),
                        MenuAction::SubBorder(5),
                        true,
                    ),
                    entry(
                        format!("Outline: {:.1}  (-)", s.sub_border_size),
                        MenuAction::SubBorder(-5),
                        false,
                    ),
                    entry(
                        format!("Outline Colour: {}", colour_name(&s.sub_border_color)),
                        MenuAction::CycleSubBorderColor,
                        false,
                    ),
                    entry(
                        format!("Border Style: {}", s.sub_border_style),
                        MenuAction::CycleSubStyle,
                        false,
                    ),
                    entry(
                        format!("Shadow: {:.1}  (+)", s.sub_shadow_offset),
                        MenuAction::SubShadow(5),
                        true,
                    ),
                    entry(
                        format!("Shadow: {:.1}  (-)", s.sub_shadow_offset),
                        MenuAction::SubShadow(-5),
                        false,
                    ),
                    entry(
                        format!("Background Box: {}", back_name(&s.sub_back_color)),
                        MenuAction::CycleSubBack,
                        false,
                    ),
                ])
            }
            MenuAction::ShowChapters => build_choices(
                &self.state.chapters,
                "No chapters",
                MenuAction::Chapter,
                self.max_rows(),
            ),
            MenuAction::ShowSpeed => {
                let rows = [50, 75, 100, 125, 150, 200, 300]
                    .into_iter()
                    .map(|s| Entry {
                        label: format!(
                            "{} {:.2}x",
                            if (self.state.speed * 100.0).round() as i32 == s {
                                "✓"
                            } else {
                                " "
                            },
                            s as f64 / 100.0
                        ),
                        action: MenuAction::SetSpeed(s),
                        divider_before: false,
                        shortcut: None,
                    })
                    .collect();
                with_back(rows)
            }
            MenuAction::ShowRecent => {
                if self.state.recent.is_empty() {
                    with_back(vec![Entry {
                        label: "    (no recent files)".into(),
                        action: MenuAction::Back,
                        divider_before: false,
                        shortcut: None,
                    }])
                } else {
                    let rows = self
                        .state
                        .recent
                        .iter()
                        .take(self.max_rows().saturating_sub(1))
                        .enumerate()
                        .map(|(i, name)| Entry {
                            label: name.clone(),
                            action: MenuAction::Recent(i),
                            divider_before: false,
                            shortcut: None,
                        })
                        .collect();
                    with_back(rows)
                }
            }
            MenuAction::ShowBookmarks => {
                let mut rows = vec![Entry {
                    label: "Add bookmark here".into(),
                    action: MenuAction::AddBookmark,
                    divider_before: false,
                    shortcut: None,
                }];
                for (ms, label) in self
                    .state
                    .bookmarks
                    .iter()
                    .take(self.max_rows().saturating_sub(2))
                {
                    rows.push(Entry {
                        label: format!("{}  {}", crate::ui::format_time(*ms), label),
                        action: MenuAction::BookmarkSeek(*ms),
                        divider_before: false,
                        shortcut: None,
                    });
                }
                with_back(rows)
            }
            MenuAction::ShowSettings => with_back(build_settings(&self.state)),
            MenuAction::ShowOpen => with_back(vec![
                entry_sc("Open File(s)...", MenuAction::OpenFile, false, "F3"),
                entry("Open URL...".into(), MenuAction::OpenUrl, false),
                entry("Downloads...".into(), MenuAction::ShowDownloads, false),
                entry("Recent Files  ›".into(), MenuAction::ShowRecent, false),
                entry(
                    "Load subtitle file...".into(),
                    MenuAction::LoadSubtitle,
                    true,
                ),
            ]),
            MenuAction::ShowTools => with_back(vec![
                entry("Screenshot".into(), MenuAction::Screenshot, false),
                entry("Bookmarks  ›".into(), MenuAction::ShowBookmarks, false),
                entry("Media Info".into(), MenuAction::ShowInfo, true),
                entry("About PotMPV".into(), MenuAction::ShowAbout, false),
                entry("Settings  ›".into(), MenuAction::ShowSettings, true),
            ]),
            MenuAction::ShowAlbum => with_back(vec![
                entry("Bookmarks  ›".into(), MenuAction::ShowBookmarks, false),
                entry("Recent Files  ›".into(), MenuAction::ShowRecent, false),
            ]),
            MenuAction::ShowPlayback => with_back(vec![
                entry(
                    if self.state.playing {
                        "Pause".into()
                    } else {
                        "Play".into()
                    },
                    MenuAction::PlayPause,
                    false,
                ),
                entry("Stop".into(), MenuAction::Stop, false),
                entry("Previous".into(), MenuAction::Previous, true),
                entry("Next".into(), MenuAction::Next, false),
                entry("Chapters  ›".into(), MenuAction::ShowChapters, true),
                entry(
                    format!("Speed: {:.2}x  ›", self.state.speed),
                    MenuAction::ShowSpeed,
                    false,
                ),
                entry(
                    format!("Repeat: {}", self.state.repeat),
                    MenuAction::CycleRepeat,
                    true,
                ),
                entry(
                    format!("Shuffle: {}", if self.state.shuffle { "on" } else { "off" }),
                    MenuAction::ToggleShuffle,
                    false,
                ),
            ]),
            MenuAction::ShowVideo => with_back(vec![
                entry(
                    format!("Aspect Ratio: {}", self.state.aspect),
                    MenuAction::CycleAspect,
                    false,
                ),
                entry(
                    format!("Rotate: {}°", self.state.rotate),
                    MenuAction::CycleRotate,
                    false,
                ),
                entry(
                    format!(
                        "Deinterlace: {}",
                        if self.state.deinterlace { "on" } else { "off" }
                    ),
                    MenuAction::ToggleDeinterlace,
                    false,
                ),
                entry_sc("Window Size 50%", MenuAction::WindowSize(50), true, "1"),
                entry_sc("Window Size 100%", MenuAction::WindowSize(100), false, "2"),
                entry_sc("Window Size 150%", MenuAction::WindowSize(150), false, "3"),
                entry_sc("Window Size 200%", MenuAction::WindowSize(200), false, "4"),
                entry_sc("Fit Window to Screen", MenuAction::WindowSize(0), false, "5"),
                entry(
                    format!(
                        "Auto Resize Window: {}",
                        if self.state.auto_resize_window { "on" } else { "off" }
                    ),
                    MenuAction::ToggleAutoResize,
                    false,
                ),
                entry("Filters  ›".into(), MenuAction::ShowFilters, true),
                entry_sc("Fullscreen", MenuAction::Fullscreen, true, "Enter"),
                entry("Screenshot".into(), MenuAction::Screenshot, false),
            ]),
            MenuAction::ShowFilters => {
                let names = ["Brightness", "Contrast", "Saturation", "Gamma", "Hue"];
                let mut rows = Vec::new();
                for (i, name) in names.iter().enumerate() {
                    rows.push(entry(
                        format!("{name}: {}  (+)", self.state.filters[i]),
                        MenuAction::AdjustFilter(i as u8, 5),
                        i == 0,
                    ));
                    rows.push(entry(
                        format!("{name}: {}  (-)", self.state.filters[i]),
                        MenuAction::AdjustFilter(i as u8, -5),
                        false,
                    ));
                }
                rows.push(entry("Reset Filters".into(), MenuAction::ResetFilters, true));
                with_back(rows)
            }
            MenuAction::ShowMisc => with_back(build_settings(&self.state)),
            _ => return false,
        };
        if action == MenuAction::Back {
            self.submenu_rect = None;
            self.submenu_action = None;
            self.submenu_entries.clear();
            self.hover = None;
            self.hover_parent = None;
            self.render();
            return true;
        }
        self.submenu_entries = entries;
        self.submenu_action = Some(action);
        self.submenu_base_pixels.clear();
        self.submenu_opened_at = Some(Instant::now());
        self.layout_submenu(action);
        self.render();
        true
    }

    fn size_for(&self, entries: &[Entry]) -> (u32, u32) {
        let (_, _, window_w, window_h) = self.anchor;
        let pad = (8.0 * self.scale).round() as i32;
        let width = entries
            .iter()
            .map(|e| measure_text(&e.label, self.text_px()))
            .fold(310.0 * self.scale, f32::max) as i32
            + (64.0 * self.scale) as i32;
        let height = pad * 2
            + self.item_h() * entries.len() as i32
            + self.divider_h() * entries.iter().filter(|e| e.divider_before).count() as i32;
        (
            width.clamp(200, (window_w as i32 - 8).max(200)) as u32,
            height.clamp(40, (window_h as i32 - 8).max(40)) as u32,
        )
    }

    fn layout_submenu(&mut self, action: MenuAction) {
        let (_, _, window_w, window_h) = self.anchor;
        let (w, h) = self.size_for(&self.submenu_entries);
        // Flush against the parent's right edge, top aligned near the
        // hovered parent row; flip to the left when it would overflow.
        let parent_row_y = self
            .entries
            .iter()
            .position(|e| e.action == action)
            .and_then(|i| self.rows_for(&self.entries).get(i).map(|r| r.0))
            .unwrap_or(0);
        let mut x = self.rect.x + self.rect.w as i32;
        if x + w as i32 > window_w as i32 - 4 {
            x = self.rect.x - w as i32;
        }
        let mut y = self.rect.y + parent_row_y - (8.0 * self.scale) as i32;
        if y + h as i32 > window_h as i32 - 4 {
            y = window_h as i32 - h as i32 - 4;
        }
        self.submenu_rect = Some(Rect {
            x: x.max(4),
            y: y.max(4),
            w,
            h,
        });
    }

    fn max_rows(&self) -> usize {
        let h = self.anchor.3 as i32;
        ((h - 60) / self.item_h().max(1)).clamp(6, 28) as usize
    }

    fn layout(&mut self) {
        let (x, y, window_w, window_h) = self.anchor;
        let (w, h) = self.size_for(&self.entries);
        let mut left = x as i32;
        let mut top = y as i32;
        if left + w as i32 > window_w as i32 - 4 {
            left = window_w as i32 - w as i32 - 4;
        }
        if top + h as i32 > window_h as i32 - 4 {
            top = window_h as i32 - h as i32 - 4;
        }
        self.rect = Rect {
            x: left.max(4),
            y: top.max(4),
            w,
            h,
        };
        self.hover = None;
        self.open = true;
        self.base_pixels.clear();
        self.render();
    }

    fn item_h(&self) -> i32 {
        (36.0 * self.scale).round().clamp(30.0, 58.0) as i32
    }

    fn divider_h(&self) -> i32 {
        (7.0 * self.scale).round().clamp(5.0, 12.0) as i32
    }

    fn text_px(&self) -> f32 {
        (19.0 * self.scale).clamp(15.0, 30.0)
    }

    /// Row rectangles in local pixel coordinates. Dividers add their height
    /// before the row that requests one.
    fn rows_for(&self, entries: &[Entry]) -> Vec<(i32, i32, usize)> {
        let pad = (8.0 * self.scale).round() as i32;
        let mut y = pad;
        let mut rows = Vec::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            if entry.divider_before {
                y += self.divider_h();
            }
            rows.push((y, self.item_h(), i));
            y += self.item_h();
        }
        rows
    }

    fn hit_list(&self, entries: &[Entry], rect: Rect, x: i32, y: i32) -> Option<usize> {
        if x < rect.x || x >= rect.x + rect.w as i32 || y < rect.y || y >= rect.y + rect.h as i32 {
            return None;
        }
        let ly = y - rect.y;
        for (row_y, row_h, index) in self.rows_for(entries) {
            if ly >= row_y && ly < row_y + row_h {
                return Some(index);
            }
        }
        None
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<MenuAction> {
        if !self.open {
            return None;
        }
        let (x, y) = (x as i32, y as i32);
        if let Some(rect) = self.submenu_rect {
            if let Some(i) = self.hit_list(&self.submenu_entries, rect, x, y) {
                return Some(self.submenu_entries[i].action);
            }
        }
        self.hit_list(&self.entries, self.rect, x, y)
            .map(|i| self.entries[i].action)
    }

    fn is_submenu_action(action: MenuAction) -> bool {
        matches!(
            action,
            MenuAction::ShowAudio
                | MenuAction::ShowSubtitle
                | MenuAction::ShowChapters
                | MenuAction::ShowSpeed
                | MenuAction::ShowRecent
                | MenuAction::ShowBookmarks
                | MenuAction::ShowSettings
                | MenuAction::ShowOpen
                | MenuAction::ShowTools
                | MenuAction::ShowAlbum
                | MenuAction::ShowPlayback
                | MenuAction::ShowVideo
                | MenuAction::ShowMisc
                | MenuAction::ShowSubtitleStyle
        )
    }

    pub fn set_hover(&mut self, x: f64, y: f64) -> bool {
        if !self.open {
            return false;
        }
        let (xi, yi) = (x as i32, y as i32);
        // Submenu first: hovering it keeps it open.
        if let Some(rect) = self.submenu_rect {
            if let Some(i) = self.hit_list(&self.submenu_entries, rect, xi, yi) {
                self.pending_close = None;
                self.pending_submenu = None;
                let next = Some((true, i));
                if next != self.hover {
                    self.hover = next;
                    self.render();
                    return true;
                }
                return false;
            }
        }
        let parent = self.hit_list(&self.entries, self.rect, xi, yi);
        match parent {
            Some(i) => {
                let action = self.entries[i].action;
                if Self::is_submenu_action(action) {
                    self.pending_close = None;
                    if self.submenu_action != Some(action)
                        && self.pending_submenu.map(|(a, _)| a) != Some(action)
                    {
                        // Short dwell before opening, like the original.
                        self.pending_submenu =
                            Some((action, Instant::now() + Duration::from_millis(90)));
                    }
                } else {
                    self.pending_submenu = None;
                    if self.submenu_rect.is_some() && self.pending_close.is_none() {
                        // Grace period so diagonal moves into the submenu
                        // don't slam it shut.
                        self.pending_close = Some(Instant::now() + Duration::from_millis(250));
                    }
                }
                self.hover_parent = Some(i);
                let next = Some((false, i));
                if next != self.hover {
                    self.hover = next;
                    self.render();
                    true
                } else {
                    false
                }
            }
            None => {
                if self.hover.is_some() {
                    self.hover = None;
                    self.render();
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn render(&mut self) {
        let parent_hover = match self.hover {
            Some((false, i)) => Some(i),
            Some((true, _)) => self.hover_parent,
            None => None,
        };
        if self.base_pixels.len() != self.rect.w as usize * self.rect.h as usize {
            self.base_pixels = self.render_list(&self.entries.clone(), self.rect, None);
        }
        self.pixels = self.base_pixels.clone();
        if let Some(i) = parent_hover {
            let entries = self.entries.clone();
            let mut px = self.base_pixels.clone();
            self.paint_hover(&mut px, &entries, self.rect, i);
            self.pixels = px;
        }
        if let Some(rect) = self.submenu_rect {
            let sub_hover = match self.hover {
                Some((true, i)) => Some(i),
                _ => None,
            };
            if self.submenu_base_pixels.len() != rect.w as usize * rect.h as usize {
                self.submenu_base_pixels =
                    self.render_list(&self.submenu_entries.clone(), rect, None);
            }
            self.submenu_pixels = self.submenu_base_pixels.clone();
            if let Some(i) = sub_hover {
                let entries = self.submenu_entries.clone();
                let mut px = self.submenu_base_pixels.clone();
                self.paint_hover(&mut px, &entries, rect, i);
                self.submenu_pixels = px;
            }
        } else {
            self.submenu_pixels.clear();
        }
    }

    /// One menu list: gradient body, double border, dividers, labels,
    /// shortcut column and the hover row.
    fn render_list(&self, entries: &[Entry], rect: Rect, hover: Option<usize>) -> Vec<u32> {
        let w = rect.w as usize;
        let h = rect.h as usize;
        let mut frame = vec![0u32; w * h];
        let pad = (8.0 * self.scale).round() as i32;
        // Subtle vertical gradient: flat fills are what made the menu look
        // cheap next to the original's shaded surface.
        for y in 0..h {
            let t = if h > 1 {
                y as f32 / (h - 1) as f32
            } else {
                0.0
            };
            let mix = |a: u32, b: u32| -> u32 {
                let (ar, ag, ab) = ((a >> 16) & 0xff, (a >> 8) & 0xff, a & 0xff);
                let (br, bg, bb) = ((b >> 16) & 0xff, (b >> 8) & 0xff, b & 0xff);
                let r = (ar as f32 + (br as f32 - ar as f32) * t) as u32;
                let g = (ag as f32 + (bg as f32 - ag as f32) * t) as u32;
                let bl = (ab as f32 + (bb as f32 - ab as f32) * t) as u32;
                (r << 16) | (g << 8) | bl
            };
            frame[y * w..(y + 1) * w].fill(mix(BG_TOP, BG_BOTTOM));
        }
        for x in 0..w {
            frame[x] = BORDER;
            frame[(h - 1) * w + x] = BORDER;
        }
        for y in 0..h {
            frame[y * w] = BORDER;
            frame[y * w + w - 1] = BORDER;
        }
        if w > 4 && h > 4 {
            for x in 1..w - 1 {
                frame[w + x] = INNER_BORDER;
                frame[(h - 2) * w + x] = INNER_BORDER;
            }
            for y in 1..h - 1 {
                frame[y * w + 1] = INNER_BORDER;
                frame[y * w + w - 2] = INNER_BORDER;
            }
        }
        let px = self.text_px();
        for (row_y, row_h, index) in self.rows_for(entries) {
            if row_y + row_h > h as i32 {
                break;
            }
            let entry = &entries[index];
            if entry.divider_before {
                let dy = row_y - self.divider_h() / 2;
                if dy >= 0 && (dy as usize) < h {
                    for x in pad..(w as i32 - pad) {
                        frame[dy as usize * w + x as usize] = 0x003a3a3a;
                    }
                    if (dy as usize) + 1 < h {
                        for x in pad..(w as i32 - pad) {
                            frame[(dy as usize + 1) * w + x as usize] = 0x00181818;
                        }
                    }
                }
            }
            let text_x = pad + (14.0 * self.scale) as i32;
            draw_ttf(
                &mut frame,
                w,
                h,
                text_x,
                row_y,
                row_h,
                &entry.label,
                px,
                TEXT,
                false,
            );
            if let Some(sc) = entry.shortcut {
                let sw = measure_text(sc, px) as i32;
                draw_ttf(
                    &mut frame,
                    w,
                    h,
                    w as i32 - pad - sw - 6,
                    row_y,
                    row_h,
                    sc,
                    px,
                    DIM_SC,
                    false,
                );
            }
        }
        if let Some(index) = hover {
            self.paint_hover(&mut frame, entries, rect, index);
        }
        frame
    }

    fn paint_hover(&self, frame: &mut [u32], entries: &[Entry], rect: Rect, index: usize) {
        let w = rect.w as usize;
        let h = rect.h as usize;
        let pad = (8.0 * self.scale).round() as i32;
        let Some((row_y, row_h, _)) = self
            .rows_for(entries)
            .into_iter()
            .find(|&(_, _, i)| i == index)
        else {
            return;
        };
        if row_y + row_h > h as i32 {
            return;
        }
        for y in row_y..row_y + row_h {
            for x in pad..(w as i32 - pad) {
                frame[y as usize * w + x as usize] = HOVER;
            }
        }
        // Top highlight line + accent bar, like the original's hover.
        for x in pad..(w as i32 - pad) {
            frame[row_y as usize * w + x as usize] = 0x00222222;
        }
        for y in row_y + 3..row_y + row_h - 3 {
            for x in pad..pad + 3 {
                frame[y as usize * w + x as usize] = HOVER;
            }
        }
        let text_x = pad + (14.0 * self.scale) as i32;
        draw_ttf(
            frame,
            w,
            h,
            text_x,
            row_y,
            row_h,
            &entries[index].label,
            self.text_px(),
            ACCENT,
            false,
        );
        if let Some(sc) = entries[index].shortcut {
            let px = self.text_px();
            let sw = measure_text(sc, px) as i32;
            draw_ttf(
                frame,
                w,
                h,
                w as i32 - pad - sw - 6,
                row_y,
                row_h,
                sc,
                px,
                ACCENT,
                false,
            );
        }
    }

    /// Compose the menu onto a full window frame (for snapshots and for the
    /// brief moment while the overlay is being mapped).
    pub fn blit(&self, frame: &mut [u32], width: u32, height: u32) {
        if !self.open {
            return;
        }
        blit_pixels(frame, width, height, &self.pixels, self.rect);
        if let Some((pixels, rect)) = self.submenu() {
            blit_pixels(frame, width, height, pixels, rect);
        }
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }
}

fn blit_pixels(frame: &mut [u32], width: u32, height: u32, pixels: &[u32], rect: Rect) {
    if pixels.len() < rect.w as usize * rect.h as usize {
        return;
    }
    let cw = width as usize;
    let ch = height as usize;
    for row in 0..rect.h as usize {
        let dy = rect.y as usize + row;
        if dy >= ch {
            break;
        }
        for col in 0..rect.w as usize {
            let dx = rect.x as usize + col;
            if dx >= cw {
                break;
            }
            frame[dy * cw + dx] = pixels[row * rect.w as usize + col];
        }
    }
}

pub fn colour_name(hex: &str) -> &'static str {
    match hex.to_ascii_uppercase().as_str() {
        "#FFFFFF" => "White",
        "#FFFF00" => "Yellow",
        "#00FFFF" => "Cyan",
        "#00FF00" => "Green",
        "#FFC0CB" => "Pink",
        "#FFA500" => "Orange",
        "#000000" => "Black",
        _ => "Custom",
    }
}

pub fn back_name(hex: &str) -> &'static str {
    match hex.to_ascii_uppercase().as_str() {
        "#00000000" => "Off",
        "#80000000" => "Black 50%",
        "#C0000000" => "Black 75%",
        "#FF000000" => "Black",
        _ => "Custom",
    }
}

fn entry(label: String, action: MenuAction, divider_before: bool) -> Entry {
    Entry {
        label,
        action,
        divider_before,
        shortcut: None,
    }
}

fn entry_sc(
    label: &str,
    action: MenuAction,
    divider_before: bool,
    shortcut: &'static str,
) -> Entry {
    Entry {
        label: label.to_string(),
        action,
        divider_before,
        shortcut: Some(shortcut),
    }
}

fn with_back(mut rows: Vec<Entry>) -> Vec<Entry> {
    rows.push(entry("< Back".into(), MenuAction::Back, true));
    rows
}

/// Choice rows, windowed around the selected item when the list is long
/// (a film can have more chapters than the window has rows).
fn build_choice_rows<F>(choices: &[MenuChoice], action: F, max: usize) -> Vec<Entry>
where
    F: Fn(Option<i64>) -> MenuAction,
{
    let max = max.max(1);
    let start = if choices.len() <= max {
        0
    } else {
        let selected = choices.iter().position(|c| c.selected).unwrap_or(0);
        selected.saturating_sub(max / 2).min(choices.len() - max)
    };
    choices
        .iter()
        .skip(start)
        .take(max)
        .map(|c| {
            entry(
                format!("{} {}", if c.selected { "✓" } else { " " }, c.label),
                action(Some(c.id)),
                false,
            )
        })
        .collect()
}

fn build_choices<F>(choices: &[MenuChoice], empty: &str, action: F, max: usize) -> Vec<Entry>
where
    F: Fn(i64) -> MenuAction,
{
    if choices.is_empty() {
        return with_back(vec![entry(
            format!("    ({empty})"),
            MenuAction::Back,
            false,
        )]);
    }
    let rows = build_choice_rows(choices, |id| action(id.unwrap_or(0)), max.saturating_sub(1));
    with_back(rows)
}

fn build_settings(state: &MenuState) -> Vec<Entry> {
    vec![
        entry(
            format!("Aspect: {}", state.aspect),
            MenuAction::CycleAspect,
            false,
        ),
        entry(
            format!("Repeat: {}", state.repeat),
            MenuAction::CycleRepeat,
            false,
        ),
        entry(
            format!("Shuffle: {}", if state.shuffle { "on" } else { "off" }),
            MenuAction::ToggleShuffle,
            false,
        ),
        entry(
            format!("Buffering cache: {}s", state.cache_secs),
            MenuAction::CycleCache,
            true,
        ),
        entry(
            format!(
                "Paste Link to Play (Ctrl+V): {}",
                if state.paste_to_play { "on" } else { "off" }
            ),
            MenuAction::TogglePasteToPlay,
            false,
        ),
        entry(
            format!(
                "Auto Resize Window: {}",
                if state.auto_resize_window { "on" } else { "off" }
            ),
            MenuAction::ToggleAutoResize,
            false,
        ),
        entry(
            format!("Rotate: {}°", state.rotate),
            MenuAction::CycleRotate,
            false,
        ),
        entry(
            format!(
                "Deinterlace: {}",
                if state.deinterlace { "on" } else { "off" }
            ),
            MenuAction::ToggleDeinterlace,
            false,
        ),
        entry(
            format!("Subtitle delay: {:+} ms  (+100)", state.sub_delay_ms),
            MenuAction::SubDelay(100),
            true,
        ),
        entry(
            format!("Subtitle delay: {:+} ms  (-100)", state.sub_delay_ms),
            MenuAction::SubDelay(-100),
            false,
        ),
        entry(
            format!("Audio delay: {:+} ms  (+100)", state.audio_delay_ms),
            MenuAction::AudioDelay(100),
            false,
        ),
        entry(
            format!("Audio delay: {:+} ms  (-100)", state.audio_delay_ms),
            MenuAction::AudioDelay(-100),
            false,
        ),
        entry(
            "Reset Subtitle/Audio Sync".into(),
            MenuAction::ResetBothSync,
            false,
        ),
        entry(
            format!("Always on Top: {}", if state.on_top { "on" } else { "off" }),
            MenuAction::AlwaysOnTop,
            true,
        ),
    ]
}

fn build_main(state: &MenuState) -> Vec<Entry> {
    // Structure/order follow the original right-click menu (reference
    // capture 02): Open / Tools / Album | Playback / Subtitles / Video /
    // Audio / Misc | Aspect / Fullscreen | Preferences / Playlist | Exit.
    if !state.has_media {
        return vec![
            entry_sc("Open File(s)...", MenuAction::OpenFile, false, "F3"),
            entry("Open  ›".into(), MenuAction::ShowOpen, false),
            entry("Tools  ›".into(), MenuAction::ShowTools, false),
            entry("Album/Favorites  ›".into(), MenuAction::ShowAlbum, false),
            entry("Misc  ›".into(), MenuAction::ShowMisc, true),
            entry_sc("Fullscreen", MenuAction::Fullscreen, true, "Enter"),
            entry_sc("Preferences...", MenuAction::ShowSettings, true, "F5"),
            entry_sc(
                if state.playlist_open {
                    "Playlist...  ✓"
                } else {
                    "Playlist..."
                },
                MenuAction::TogglePlaylist,
                false,
                "F6",
            ),
            entry_sc("Exit", MenuAction::Exit, true, "Alt+F4"),
        ];
    }
    vec![
        entry_sc("Open File(s)...", MenuAction::OpenFile, false, "F3"),
        entry("Open  ›".into(), MenuAction::ShowOpen, false),
        entry("Tools  ›".into(), MenuAction::ShowTools, false),
        entry("Album/Favorites  ›".into(), MenuAction::ShowAlbum, false),
        entry_sc("Close Playback", MenuAction::Stop, false, "F4"),
        entry("Playback  ›".into(), MenuAction::ShowPlayback, true),
        entry("Subtitles  ›".into(), MenuAction::ShowSubtitle, false),
        entry("Video  ›".into(), MenuAction::ShowVideo, false),
        entry("Audio  ›".into(), MenuAction::ShowAudio, false),
        entry("Misc  ›".into(), MenuAction::ShowMisc, false),
        entry(
            format!("Aspect Ratio: {}", state.aspect),
            MenuAction::CycleAspect,
            true,
        ),
        entry_sc("Fullscreen", MenuAction::Fullscreen, false, "Enter"),
        entry_sc("Preferences...", MenuAction::ShowSettings, true, "F5"),
        entry_sc(
            if state.playlist_open {
                "Playlist...  ✓"
            } else {
                "Playlist..."
            },
            MenuAction::TogglePlaylist,
            false,
            "F6",
        ),
        entry_sc("Exit", MenuAction::Exit, true, "Alt+F4"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> MenuState {
        MenuState {
            has_media: true,
            playing: true,
            speed: 1.0,
            audio_tracks: vec![
                MenuChoice {
                    label: "English".into(),
                    id: 1,
                    selected: true,
                },
                MenuChoice {
                    label: "Persian".into(),
                    id: 2,
                    selected: false,
                },
            ],
            ..MenuState::default()
        }
    }

    #[test]
    fn menu_rows_map_to_actions() {
        let mut menu = Menu::default();
        menu.open_at(20.0, 20.0, 1000, 700, 1.0, state());
        let rect = menu.rect();
        assert_eq!(
            menu.hit((rect.x + 30) as f64, (rect.y + 10) as f64),
            Some(MenuAction::OpenFile)
        );
        assert_eq!(
            menu.hit((rect.x + 30) as f64, (rect.y + 10 + 40) as f64),
            Some(MenuAction::ShowOpen)
        );
    }

    #[test]
    fn submenu_navigation_and_back() {
        let mut menu = Menu::default();
        menu.open_at(20.0, 20.0, 1000, 700, 1.0, state());
        assert!(menu.navigate(MenuAction::ShowAudio));
        // Cascading: parent stays, submenu opens beside it.
        let rect = menu.rect();
        assert_eq!(
            menu.hit((rect.x + 30) as f64, (rect.y + 10) as f64),
            Some(MenuAction::OpenFile)
        );
        let (_, sub) = menu.submenu().expect("submenu open");
        assert!(sub.x >= rect.x + rect.w as i32 - 16 || sub.x + sub.w as i32 <= rect.x + 16);
        assert_eq!(
            menu.hit((sub.x + 30) as f64, (sub.y + 10) as f64),
            Some(MenuAction::SelectAudio(1))
        );
        assert!(menu.navigate(MenuAction::Back));
        let rect = menu.rect();
        assert_eq!(
            menu.hit((rect.x + 30) as f64, (rect.y + 10) as f64),
            Some(MenuAction::OpenFile)
        );
        assert!(!menu.navigate(MenuAction::Exit));
    }

    #[test]
    fn menu_is_clamped_inside_the_window() {
        let mut menu = Menu::default();
        menu.open_at(990.0, 690.0, 1000, 700, 1.0, MenuState::default());
        let rect = menu.rect();
        assert!(rect.x >= 4 && rect.x + rect.w as i32 <= 1000);
        assert!(rect.y >= 4 && rect.y + rect.h as i32 <= 700);
    }

    #[test]
    fn idle_menu_has_open_file_and_no_playback_rows() {
        let entries = build_main(&MenuState::default());
        let actions: Vec<MenuAction> = entries.iter().map(|e| e.action).collect();
        assert_eq!(actions.first(), Some(&MenuAction::OpenFile));
        assert!(!actions.contains(&MenuAction::PlayPause));
        assert!(!actions.contains(&MenuAction::Stop));
        assert!(actions.contains(&MenuAction::Exit));
    }

    #[test]
    fn hover_same_row_is_noop_and_submenu_waits_for_dwell() {
        let mut menu = Menu::default();
        menu.open_at(20.0, 20.0, 1000, 700, 1.0, state());
        let rect = menu.rect();
        // Playback row is index 5.
        let y = (rect.y + 8 + 5 * 36 + 18) as f64;
        assert!(menu.set_hover((rect.x + 40) as f64, y));
        assert!(!menu.set_hover((rect.x + 40) as f64, y));
        // Submenu does not flash open instantly.
        assert!(menu.submenu().is_none());
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(menu.tick());
        assert!(menu.submenu().is_some());
    }

    #[test]
    fn menu_closes_on_outside_click() {
        let mut menu = Menu::default();
        menu.open_at(20.0, 20.0, 800, 600, 1.0, MenuState::default());
        assert_eq!(menu.hit(1.0, 1.0), None);
        menu.close();
        assert!(!menu.is_open());
    }
}
