//! In-window panels that are not part of the `.dsf` layout: the playlist
//! dock and the main menu.
//!
//! The dock mirrors the original PotMPV panel structure: `Browser |
//! Playlist` tabs on top, a `Default | This PC | +` tab row under them,
//! a numbered icon list (home folders, drives, media files) with a path
//! tooltip on hover, and a slim bottom toolbar (move, ADD, DEL, SORT,
//! search). Colours follow the stock dark skin; the yellow accent matches
//! the seek bar sprite.

use std::path::PathBuf;

use pot_skin::{fill_rect, fill_rect_alpha, Rect};

use crate::ui::{draw_ttf, ellipsize, measure_text};

const BG: u32 = 0x002b2b2b;
const TAB_BG: u32 = 0x00222222;
const TAB_ACTIVE: u32 = 0x003a3a3a;
const FOOTER: u32 = 0x00262626;
const BORDER: u32 = 0x001a1a1a;
const TEXT: u32 = 0x00e6e6e6;
const DIM: u32 = 0x009a9a9a;
const HOVER: u32 = 0x00383838;
const CURRENT: u32 = 0x002f5f9e;
const CURRENT_TEXT: u32 = 0x006db3ff;
const SELECTED: u32 = 0x003a4a5f;
const ACCENT: u32 = 0x00fae100;
const FOLDER: u32 = 0x00f2c94c;
const FOLDER_BLUE: u32 = 0x004fa3ff;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistHit {
    /// Click inside the panel but not on a control: consume it so skin
    /// buttons underneath the dock do not fire through it.
    Consumed,
    Close,
    /// Playlist row: play it.
    Item(usize),
    /// Extra-tab playlist row: play that path.
    ExtraItem(usize),
    /// Browser row: folder navigates, media file plays.
    BrowserItem(usize),
    /// Append files picked in the Open dialog.
    Add,
    /// Remove the currently playing item.
    RemoveCurrent,
    /// Move the currently playing item one row up/down.
    MoveCurrentUp,
    MoveCurrentDown,
    /// Sort the playlist by file name.
    Sort,
    /// Focus/blur the search field.
    SearchToggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Browser,
    Playlist,
}

#[derive(Debug, Clone)]
struct BrowserEntry {
    name: String,
    path: PathBuf,
    kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Folder,
    Drive,
    Music,
    Video,
    Network,
    Parent,
    File,
}

#[derive(Debug)]
pub struct Playlist {
    open: bool,
    tab: PanelTab,
    /// Extra user playlist tabs created with `+`; each owns its
    /// own item list (seeded from the live playlist at creation).
    extra_tabs: Vec<String>,
    extra_items: Vec<Vec<String>>,
    active_extra: Option<usize>,
    items: Vec<String>,
    paths: Vec<String>,
    current: usize,
    selected: Option<usize>,
    browser_selected: Option<usize>,
    /// Per-item (resume_ms, duration_ms, finished) from MediaDB.
    watched: Vec<Option<(u64, u64, bool)>>,
    scroll: usize,
    scroll_px: f32,
    scroll_target_px: f32,
    browser_dir: Option<PathBuf>,
    browser_scroll: usize,
    browser_scroll_px: f32,
    browser_scroll_target_px: f32,
    search: String,
    search_focus: bool,
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            open: false,
            tab: PanelTab::Playlist,
            extra_tabs: Vec::new(),
            extra_items: Vec::new(),
            active_extra: None,
            items: Vec::new(),
            paths: Vec::new(),
            current: 0,
            selected: None,
            browser_selected: None,
            watched: Vec::new(),
            scroll: 0,
            scroll_px: 0.0,
            scroll_target_px: 0.0,
            browser_dir: None,
            browser_scroll: 0,
            browser_scroll_px: 0.0,
            browser_scroll_target_px: 0.0,
            search: String::new(),
            search_focus: false,
        }
    }
}

impl Playlist {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.ensure_current_visible(20);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.search_focus = false;
    }

    pub fn set_items(&mut self, items: &[String], current: usize) {
        self.paths = items.to_vec();
        self.items = items
            .iter()
            .map(|path| crate::stream::display_name(path))
            .collect();
        self.current = current.min(self.items.len().saturating_sub(1));
        if self.watched.len() != self.items.len() {
            self.watched.resize(self.items.len(), None);
        }
        self.ensure_current_visible(20);
    }

    pub fn set_watched(&mut self, watched: Vec<Option<(u64, u64, bool)>>) {
        self.watched = watched;
        self.watched.resize(self.items.len(), None);
    }

    pub fn browser_is_file(&self, index: usize) -> bool {
        self.browser_entries()
            .get(index)
            .map(|e| e.kind == EntryKind::File)
            .unwrap_or(false)
    }

    /// Advance smooth-scroll animation; returns true while still moving.
    pub fn tick(&mut self) -> bool {
        let mut moving = false;
        for (cur, target) in [
            (&mut self.scroll_px, self.scroll_target_px),
            (&mut self.browser_scroll_px, self.browser_scroll_target_px),
        ] {
            let diff = target - *cur;
            if diff.abs() > 0.5 {
                *cur += diff * 0.28;
                moving = true;
            } else if *cur != target {
                *cur = target;
            }
        }
        moving
    }

    // -- search ---------------------------------------------------------
    pub fn search_active(&self) -> bool {
        self.search_focus
    }

    pub fn search_push(&mut self, ch: char) {
        if self.search_focus && !ch.is_control() {
            self.search.push(ch);
            self.scroll = 0;
            self.scroll_px = 0.0;
            self.scroll_target_px = 0.0;
            self.browser_scroll = 0;
            self.browser_scroll_px = 0.0;
            self.browser_scroll_target_px = 0.0;
        }
    }

    pub fn search_backspace(&mut self) {
        if self.search_focus {
            self.search.pop();
        }
    }

    pub fn search_escape(&mut self) {
        self.search.clear();
        self.search_focus = false;
    }

    fn matches(&self, name: &str) -> bool {
        self.search.is_empty() || name.to_lowercase().contains(&self.search.to_lowercase())
    }

    /// Playlist indices surviving the search filter, in order.
    fn visible_items(&self) -> Vec<usize> {
        if let Some(tab) = self.active_extra {
            let items = self.extra_items.get(tab).cloned().unwrap_or_default();
            return (0..items.len())
                .filter(|&i| self.matches(&crate::stream::display_name(&items[i])))
                .collect();
        }
        (0..self.items.len())
            .filter(|&i| self.matches(&self.items[i]))
            .collect()
    }

    pub fn extra_active(&self) -> bool {
        self.active_extra.is_some()
    }

    pub fn extra_path(&self, index: usize) -> Option<String> {
        self.extra_items
            .get(self.active_extra?)?
            .get(index)
            .cloned()
    }

    pub fn extra_add(&mut self, paths: &[String]) {
        if let Some(tab) = self.active_extra {
            if let Some(items) = self.extra_items.get_mut(tab) {
                items.extend(paths.iter().cloned());
            }
        }
    }

    pub fn extra_remove_selected(&mut self) {
        if let (Some(tab), Some(sel)) = (self.active_extra, self.selected) {
            if let Some(items) = self.extra_items.get_mut(tab) {
                if sel < items.len() {
                    items.remove(sel);
                }
            }
            self.selected = None;
        }
    }

    pub fn extra_sort(&mut self) {
        if let Some(tab) = self.active_extra {
            if let Some(items) = self.extra_items.get_mut(tab) {
                items.sort_by(|a, b| {
                    crate::stream::display_name(a)
                        .to_lowercase()
                        .cmp(&crate::stream::display_name(b).to_lowercase())
                });
            }
        }
    }

    pub fn extra_move_selected(&mut self, delta: i32) {
        if let (Some(tab), Some(sel)) = (self.active_extra, self.selected) {
            let target = sel as i32 + delta;
            if let Some(items) = self.extra_items.get_mut(tab) {
                if target >= 0 && (target as usize) < items.len() && sel < items.len() {
                    items.swap(sel, target as usize);
                    self.selected = Some(target as usize);
                }
            }
        }
    }

    // -- browser --------------------------------------------------------
    fn browser_entries(&self) -> Vec<BrowserEntry> {
        let mut out = Vec::new();
        match &self.browser_dir {
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                if let Some(home) = &home {
                    for (name, kind) in [
                        ("Desktop", EntryKind::Folder),
                        ("Downloads", EntryKind::Folder),
                        ("Music", EntryKind::Music),
                        ("Videos", EntryKind::Video),
                        ("Pictures", EntryKind::Folder),
                        ("Documents", EntryKind::Folder),
                    ] {
                        let path = home.join(name);
                        if path.is_dir() {
                            out.push(BrowserEntry {
                                name: name.to_string(),
                                path,
                                kind,
                            });
                        }
                    }
                    out.push(BrowserEntry {
                        name: "Home".to_string(),
                        path: home.clone(),
                        kind: EntryKind::Folder,
                    });
                }
                // Mounted volumes, like the original's drive list.
                let user = std::env::var("USER").unwrap_or_default();
                for base in [
                    PathBuf::from(format!("/media/{user}")),
                    PathBuf::from(format!("/run/media/{user}")),
                ] {
                    if let Ok(rd) = std::fs::read_dir(&base) {
                        let mut drives: Vec<_> = rd
                            .filter_map(|e| e.ok())
                            .map(|e| e.path())
                            .filter(|p| p.is_dir())
                            .collect();
                        drives.sort();
                        for path in drives {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if !out.iter().any(|e: &BrowserEntry| e.path == path) {
                                out.push(BrowserEntry {
                                    name: format!("[{name}]"),
                                    path,
                                    kind: EntryKind::Drive,
                                });
                            }
                        }
                    }
                }
                // Network shares mounted by GVFS (SMB/NFS/WebDAV from
                // the file manager). Only show the row when the GVFS
                // mount dir exists; it navigates like a folder.
                let uid = std::env::var("XDG_RUNTIME_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| PathBuf::from("/run/user/1000"));
                let gvfs = uid.join("gvfs");
                if gvfs.is_dir() {
                    out.push(BrowserEntry {
                        name: "Network".to_string(),
                        path: gvfs,
                        kind: EntryKind::Network,
                    });
                }
            }
            Some(dir) => {
                if let Some(parent) = dir.parent() {
                    out.push(BrowserEntry {
                        name: "..".to_string(),
                        path: parent.to_path_buf(),
                        kind: EntryKind::Parent,
                    });
                }
                let mut dirs = Vec::new();
                let mut files = Vec::new();
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for entry in rd.filter_map(|e| e.ok()) {
                        let path = entry.path();
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with('.') {
                            continue;
                        }
                        if path.is_dir() {
                            dirs.push(BrowserEntry {
                                name,
                                path,
                                kind: EntryKind::Folder,
                            });
                        } else if is_media_file(&path) {
                            files.push(BrowserEntry {
                                name,
                                path,
                                kind: EntryKind::File,
                            });
                        }
                    }
                }
                dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                out.extend(dirs);
                out.extend(files);
            }
        }
        out.into_iter().filter(|e| self.matches(&e.name)).collect()
    }

    /// Activate a browser row: folders navigate inside the panel,
    /// media files return their path for playback.
    pub fn browser_activate(&mut self, index: usize) -> Option<String> {
        let entries = self.browser_entries();
        let entry = entries.get(index)?;
        match entry.kind {
            EntryKind::File => Some(entry.path.to_string_lossy().into_owned()),
            _ => {
                // The root ".." of This PC goes back to the drive list.
                if entry.kind == EntryKind::Parent
                    && self
                        .browser_dir
                        .as_ref()
                        .map(|d| d.parent().is_none())
                        .unwrap_or(false)
                {
                    self.browser_dir = None;
                } else {
                    self.browser_dir = Some(entry.path.clone());
                }
                self.browser_scroll = 0;
                self.browser_scroll_px = 0.0;
                self.browser_scroll_target_px = 0.0;
                self.browser_selected = None;
                None
            }
        }
    }

    // -- geometry -------------------------------------------------------
    fn top_tab_h(scale: f32) -> i32 {
        (34.0 * scale).round().clamp(28.0, 48.0) as i32
    }

    fn sub_tab_h(scale: f32) -> i32 {
        (30.0 * scale).round().clamp(24.0, 42.0) as i32
    }

    fn header_h(scale: f32) -> i32 {
        Self::top_tab_h(scale) + Self::sub_tab_h(scale)
    }

    fn row_h(scale: f32) -> i32 {
        (30.0 * scale).round().clamp(24.0, 44.0) as i32
    }

    fn footer_h(scale: f32) -> i32 {
        (38.0 * scale).round().clamp(30.0, 54.0) as i32
    }

    pub fn width(scale: f32) -> u32 {
        (330.0 * scale).round().clamp(260.0, 520.0) as u32
    }

    fn visible_rows(&self, rect: Rect, scale: f32) -> usize {
        let body = (rect.h as i32 - Self::header_h(scale) - Self::footer_h(scale)).max(0);
        (body / Self::row_h(scale).max(1)).max(0) as usize
    }

    fn list_len(&self) -> usize {
        match self.tab {
            PanelTab::Playlist => self.visible_items().len(),
            PanelTab::Browser => self.browser_entries().len(),
        }
    }

    pub fn ensure_current_visible(&mut self, rows_hint: usize) {
        let rows = rows_hint.max(1);
        if self.current < self.scroll {
            self.scroll = self.current;
        } else if self.current >= self.scroll + rows {
            self.scroll = self.current + 1 - rows;
        }
        self.clamp_scroll(rows);
        let px = self.scroll as f32 * Self::row_h(1.0) as f32;
        if (self.scroll_target_px - px).abs() > Self::row_h(1.0) as f32 * 2.0 {
            self.scroll_px = px;
            self.scroll_target_px = px;
        }
    }

    fn clamp_scroll(&mut self, rows: usize) {
        self.scroll = self
            .scroll
            .min(self.items.len().saturating_sub(rows.max(1)));
    }

    pub fn scroll_by(&mut self, delta: f32, rect: Rect, scale: f32) {
        // Pixel-based smooth scrolling: wheel moves a target offset and
        // tick() eases the drawn offset toward it every frame, instead of
        // jumping whole rows (the old "forced" feel).
        let rows = self.visible_rows(rect, scale).max(1);
        let row_h = Self::row_h(scale) as f32;
        let len = self.list_len();
        let max_px = (len.saturating_sub(rows) as f32 * row_h).max(0.0);
        let step = delta * row_h * 2.5;
        match self.tab {
            PanelTab::Playlist => {
                self.scroll_target_px = (self.scroll_target_px - step).clamp(0.0, max_px);
                self.scroll = (self.scroll_target_px / row_h) as usize;
            }
            PanelTab::Browser => {
                self.browser_scroll_target_px =
                    (self.browser_scroll_target_px - step).clamp(0.0, max_px);
                self.browser_scroll = (self.browser_scroll_target_px / row_h) as usize;
            }
        }
    }

    fn scroll_px(&self) -> f32 {
        match self.tab {
            PanelTab::Playlist => self.scroll_px,
            PanelTab::Browser => self.browser_scroll_px,
        }
    }

    /// Top tab rectangles: Browser, Playlist (+ close button at right).
    fn top_tabs(rect: Rect, scale: f32) -> [(Rect, PanelTab, &'static str); 2] {
        let h = Self::top_tab_h(scale);
        let close_w = h;
        let avail = (rect.w as i32 - close_w).max(40);
        let bw = avail / 2;
        [
            (
                Rect {
                    x: rect.x,
                    y: rect.y,
                    w: bw as u32,
                    h: h as u32,
                },
                PanelTab::Browser,
                "Browser",
            ),
            (
                Rect {
                    x: rect.x + bw,
                    y: rect.y,
                    w: (avail - bw) as u32,
                    h: h as u32,
                },
                PanelTab::Playlist,
                "Playlist",
            ),
        ]
    }

    fn close_rect(rect: Rect, scale: f32) -> Rect {
        let h = Self::top_tab_h(scale);
        Rect {
            x: rect.x + rect.w as i32 - h,
            y: rect.y,
            w: h as u32,
            h: h as u32,
        }
    }

    /// Sub-tab row: Default | This PC | extra tabs... | +
    /// Returns (rect, label, action) where action: 0=Default,1=ThisPC,
    /// 2=plus, 3+i = extra tab i.
    fn sub_tabs(&self, rect: Rect, scale: f32) -> Vec<(Rect, String, usize)> {
        let y = rect.y + Self::top_tab_h(scale);
        let h = Self::sub_tab_h(scale);
        let px = 14.0 * scale;
        let mut labels: Vec<(String, usize)> = vec![("Default".into(), 0), ("This PC".into(), 1)];
        for (i, name) in self.extra_tabs.iter().enumerate() {
            labels.push((name.clone(), 3 + i));
        }
        labels.push(("+".into(), 2));
        let mut out = Vec::new();
        let mut x = rect.x;
        for (label, action) in labels {
            let w = if label == "+" {
                h
            } else {
                (measure_text(&label, px) as i32 + (28.0 * scale) as i32).max(56)
            };
            if x + w > rect.x + rect.w as i32 {
                break;
            }
            out.push((
                Rect {
                    x,
                    y,
                    w: w as u32,
                    h: h as u32,
                },
                label,
                action,
            ));
            x += w;
        }
        out
    }

    /// Footer: [▲][▼][ADD][DEL][SORT][search field]
    fn footer_controls(rect: Rect, scale: f32) -> Vec<(Rect, PlaylistHit, &'static str)> {
        let footer_y = rect.y + rect.h as i32 - Self::footer_h(scale);
        let pad = (5.0 * scale).round() as i32;
        let gap = (4.0 * scale).round() as i32;
        let bh = Self::footer_h(scale) - pad * 2;
        let specs: [(PlaylistHit, &str, f32); 5] = [
            (PlaylistHit::MoveCurrentUp, "▲", 30.0),
            (PlaylistHit::MoveCurrentDown, "▼", 30.0),
            (PlaylistHit::Add, "ADD", 46.0),
            (PlaylistHit::RemoveCurrent, "DEL", 46.0),
            (PlaylistHit::Sort, "SORT", 54.0),
        ];
        let mut out = Vec::new();
        let mut x = rect.x + pad;
        for (hit, label, base_w) in specs {
            let bw = (base_w * scale).round() as i32;
            out.push((
                Rect {
                    x,
                    y: footer_y + pad,
                    w: bw as u32,
                    h: bh.max(10) as u32,
                },
                hit,
                label,
            ));
            x += bw + gap;
        }
        // Search field takes the rest.
        let sw = (rect.x + rect.w as i32 - pad - x).max(30);
        out.push((
            Rect {
                x,
                y: footer_y + pad,
                w: sw as u32,
                h: bh.max(10) as u32,
            },
            PlaylistHit::SearchToggle,
            "",
        ));
        out
    }

    pub fn hit(&mut self, rect: Rect, x: f64, y: f64, scale: f32) -> Option<PlaylistHit> {
        let x = x as i32;
        let y = y as i32;
        if x < rect.x || x >= rect.x + rect.w as i32 || y < rect.y || y >= rect.y + rect.h as i32 {
            return None;
        }
        let inside = |r: Rect| x >= r.x && x < r.x + r.w as i32 && y >= r.y && y < r.y + r.h as i32;
        if y < rect.y + Self::top_tab_h(scale) {
            if inside(Self::close_rect(rect, scale)) {
                return Some(PlaylistHit::Close);
            }
            for (tab_rect, tab, _) in Self::top_tabs(rect, scale) {
                if inside(tab_rect) {
                    self.tab = tab;
                    if tab == PanelTab::Playlist {
                        self.active_extra = None;
                    }
                    return Some(PlaylistHit::Consumed);
                }
            }
            return Some(PlaylistHit::Consumed);
        }
        if y < rect.y + Self::header_h(scale) {
            for (tab_rect, _label, action) in self.sub_tabs(rect, scale) {
                if inside(tab_rect) {
                    match action {
                        0 => {
                            self.tab = PanelTab::Playlist;
                            self.active_extra = None;
                        }
                        1 => {
                            // This PC remembers where the user navigated:
                            // switching to Default and back must not reset
                            // the browser path, selection, or scroll.
                            self.tab = PanelTab::Browser;
                        }
                        2 => {
                            let n = self.extra_tabs.len() + 2;
                            self.extra_tabs.push(format!("Playlist {n}"));
                            self.extra_items.push(self.paths.clone());
                            self.active_extra = Some(self.extra_tabs.len() - 1);
                            self.tab = PanelTab::Playlist;
                        }
                        other => {
                            self.active_extra = Some(other - 3);
                            self.tab = PanelTab::Playlist;
                        }
                    }
                    return Some(PlaylistHit::Consumed);
                }
            }
            return Some(PlaylistHit::Consumed);
        }
        let footer = Self::footer_h(scale);
        if y >= rect.y + rect.h as i32 - footer {
            for (btn, hit, _) in Self::footer_controls(rect, scale) {
                if inside(btn) {
                    if hit == PlaylistHit::SearchToggle {
                        self.search_focus = !self.search_focus;
                        return Some(PlaylistHit::Consumed);
                    }
                    // DEL/SORT/move only make sense on the playlist tab.
                    if self.tab == PanelTab::Browser && hit != PlaylistHit::Add {
                        return Some(PlaylistHit::Consumed);
                    }
                    return Some(hit);
                }
            }
            return Some(PlaylistHit::Consumed);
        }
        let row_h = Self::row_h(scale);
        let row = (((y - rect.y - Self::header_h(scale)) as f32 + self.scroll_px()) / row_h as f32)
            .floor()
            .max(0.0) as usize;
        let index = row;
        match self.tab {
            PanelTab::Playlist => {
                let visible = self.visible_items();
                match visible.get(index) {
                    Some(&i) => {
                        self.selected = Some(i);
                        if self.active_extra.is_some() {
                            Some(PlaylistHit::ExtraItem(i))
                        } else {
                            Some(PlaylistHit::Item(i))
                        }
                    }
                    None => Some(PlaylistHit::Consumed),
                }
            }
            PanelTab::Browser => {
                if index < self.browser_entries().len() {
                    self.browser_selected = Some(index);
                    Some(PlaylistHit::BrowserItem(index))
                } else {
                    Some(PlaylistHit::Consumed)
                }
            }
        }
    }

    pub fn draw(
        &self,
        frame: &mut [u32],
        width: u32,
        height: u32,
        rect: Rect,
        scale: f32,
        pointer: Option<(f64, f64)>,
    ) {
        let w = width as usize;
        let h = height as usize;
        let inside = |r: Rect| {
            pointer
                .map(|(px, py)| {
                    px >= r.x as f64
                        && px < (r.x + r.w as i32) as f64
                        && py >= r.y as f64
                        && py < (r.y + r.h as i32) as f64
                })
                .unwrap_or(false)
        };
        fill_rect(frame, w, h, rect, BG);
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: rect.x,
                y: rect.y,
                w: 1,
                h: rect.h,
            },
            BORDER,
        );

        // Top tabs: Browser | Playlist
        let tab_px = (15.0 * scale).clamp(12.0, 22.0);
        for (tab_rect, tab, label) in Self::top_tabs(rect, scale) {
            let active = self.tab == tab;
            fill_rect(
                frame,
                w,
                h,
                tab_rect,
                if active { TAB_ACTIVE } else { TAB_BG },
            );
            if active {
                fill_rect(
                    frame,
                    w,
                    h,
                    Rect {
                        x: tab_rect.x,
                        y: tab_rect.y,
                        w: tab_rect.w,
                        h: 2,
                    },
                    ACCENT,
                );
            }
            let tw = measure_text(label, tab_px) as i32;
            draw_ttf(
                frame,
                w,
                h,
                tab_rect.x + ((tab_rect.w as i32 - tw) / 2).max(2),
                tab_rect.y,
                tab_rect.h as i32,
                label,
                tab_px,
                if active { TEXT } else { DIM },
                false,
            );
        }
        let close = Self::close_rect(rect, scale);
        fill_rect(frame, w, h, close, TAB_BG);
        if inside(close) {
            fill_rect_alpha(frame, w, h, close, 0x00ffffff, 26);
        }
        draw_ttf(
            frame,
            w,
            h,
            close.x + (close.w as i32 - 8) / 2,
            close.y,
            close.h as i32,
            "x",
            tab_px,
            DIM,
            false,
        );

        // Sub-tab row: Default | This PC | ... | +
        let sub_y = rect.y + Self::top_tab_h(scale);
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: rect.x,
                y: sub_y,
                w: rect.w,
                h: Self::sub_tab_h(scale) as u32,
            },
            TAB_BG,
        );
        let sub_px = (14.0 * scale).clamp(11.0, 20.0);
        for (tab_rect, label, action) in self.sub_tabs(rect, scale) {
            let active = match action {
                0 => self.tab == PanelTab::Playlist && self.active_extra.is_none(),
                1 => self.tab == PanelTab::Browser,
                2 => false,
                other => self.active_extra == Some(other - 3),
            };
            if active {
                fill_rect(frame, w, h, tab_rect, TAB_ACTIVE);
            } else if inside(tab_rect) {
                fill_rect(frame, w, h, tab_rect, HOVER);
            }
            let tw = measure_text(&label, sub_px) as i32;
            draw_ttf(
                frame,
                w,
                h,
                tab_rect.x + ((tab_rect.w as i32 - tw) / 2).max(2),
                tab_rect.y,
                tab_rect.h as i32,
                &label,
                sub_px,
                if active { TEXT } else { DIM },
                false,
            );
        }

        let body_top = rect.y + Self::header_h(scale);
        let footer = Rect {
            x: rect.x,
            y: rect.y + rect.h as i32 - Self::footer_h(scale),
            w: rect.w,
            h: Self::footer_h(scale) as u32,
        };
        fill_rect(frame, w, h, footer, FOOTER);
        fill_rect(
            frame,
            w,
            h,
            Rect {
                x: rect.x,
                y: footer.y,
                w: rect.w,
                h: 1,
            },
            BORDER,
        );

        let rows = self.visible_rows(rect, scale);
        let row_h = Self::row_h(scale);
        let row_px = (15.0 * scale).clamp(12.0, 22.0);
        let mut tooltip: Option<(String, i32, i32)> = None;

        // Build the row list for the active tab: (number, icon, name,
        // full path for tooltip, is_current)
        let mut list: Vec<(
            usize,
            EntryKind,
            String,
            String,
            bool,
            Option<(u64, u64, bool)>,
            bool,
        )> = Vec::new();
        match self.tab {
            PanelTab::Playlist => {
                for (n, i) in self.visible_items().into_iter().enumerate() {
                    if let Some(tab) = self.active_extra {
                        let path = self
                            .extra_items
                            .get(tab)
                            .and_then(|items| items.get(i))
                            .cloned()
                            .unwrap_or_default();
                        list.push((
                            n + 1,
                            EntryKind::File,
                            crate::stream::display_name(&path),
                            path,
                            false,
                            None,
                            self.selected == Some(i),
                        ));
                    } else {
                        list.push((
                            n + 1,
                            EntryKind::File,
                            self.items[i].clone(),
                            self.paths.get(i).cloned().unwrap_or_default(),
                            i == self.current,
                            self.watched.get(i).copied().flatten(),
                            self.selected == Some(i),
                        ));
                    }
                }
            }
            PanelTab::Browser => {
                for (n, e) in self.browser_entries().into_iter().enumerate() {
                    list.push((
                        n + 1,
                        e.kind,
                        e.name,
                        e.path.to_string_lossy().into_owned(),
                        false,
                        None,
                        self.browser_selected == Some(n),
                    ));
                }
            }
        }

        if list.is_empty() {
            let msg = if !self.search.is_empty() {
                "No matches"
            } else if self.tab == PanelTab::Playlist {
                "Playlist is empty"
            } else {
                "Empty folder"
            };
            draw_ttf(
                frame,
                w,
                h,
                rect.x + 14,
                body_top,
                row_h * 2,
                msg,
                row_px,
                DIM,
                false,
            );
        }

        // Snapshot header/footer so fractional smooth-scroll rows sliding
        // under them can be clipped by restoring those strips afterwards.
        let snap = |frame: &[u32], y0: i32, y1: i32| -> Vec<u32> {
            let mut out = Vec::new();
            for yy in y0.max(0)..y1.min(h as i32) {
                let start = yy as usize * w + rect.x.max(0) as usize;
                let end = (yy as usize * w + (rect.x + rect.w as i32).min(w as i32) as usize)
                    .min(frame.len());
                if start < end {
                    out.extend_from_slice(&frame[start..end]);
                }
            }
            out
        };
        let saved_top = snap(frame, rect.y, body_top);
        let saved_bottom = snap(frame, footer.y, rect.y + rect.h as i32);
        let scroll_px = self.scroll_px();
        let scroll = (scroll_px / row_h as f32).floor().max(0.0) as usize;
        let frac = (scroll_px - scroll as f32 * row_h as f32) as i32;
        for row in 0..rows + 1 {
            let index = scroll + row;
            let Some((number, kind, name, full, is_current, watched, is_selected)) =
                list.get(index)
            else {
                break;
            };
            let y = body_top + row as i32 * row_h - frac;
            let item_rect = Rect {
                x: rect.x + 1,
                y,
                w: rect.w.saturating_sub(1),
                h: row_h as u32,
            };
            let hot = inside(item_rect);
            if *is_current {
                fill_rect(frame, w, h, item_rect, CURRENT);
                fill_rect(
                    frame,
                    w,
                    h,
                    Rect {
                        x: item_rect.x,
                        y,
                        w: 3,
                        h: row_h as u32,
                    },
                    ACCENT,
                );
            } else if *is_selected {
                fill_rect(frame, w, h, item_rect, SELECTED);
            } else if hot {
                fill_rect(frame, w, h, item_rect, HOVER);
            }
            if hot && !full.is_empty() {
                if let Some((px, py)) = pointer {
                    tooltip = Some((full.clone(), px as i32, py as i32));
                }
            }
            let num = format!("{number}.");
            draw_ttf(
                frame,
                w,
                h,
                rect.x + (8.0 * scale) as i32,
                y,
                row_h,
                &num,
                row_px,
                if *is_current { ACCENT } else { DIM },
                false,
            );
            let icon_x = rect.x + (34.0 * scale) as i32;
            draw_icon(frame, w, h, icon_x, y + (row_h - 16) / 2, *kind, scale);
            let text_x = icon_x + (24.0 * scale) as i32;
            // Right side: duration + watched/resume marker, like the
            // original (playing row blue, watched rows carry their time).
            let mut right_w = 0i32;
            if let Some((resume_ms, duration_ms, finished)) = watched {
                let marker = if *finished {
                    "seen".to_string()
                } else if *resume_ms > 0 {
                    format!("seen {}", crate::ui::format_time(*resume_ms))
                } else {
                    "seen".to_string()
                };
                let dur = if *duration_ms > 0 {
                    crate::ui::format_time(*duration_ms)
                } else {
                    String::new()
                };
                let right = if dur.is_empty() {
                    marker
                } else {
                    format!("{marker}  {dur}")
                };
                right_w = measure_text(&right, row_px * 0.85) as i32 + 14;
                draw_ttf(
                    frame,
                    w,
                    h,
                    rect.x + rect.w as i32 - right_w + 4,
                    y,
                    row_h,
                    &right,
                    row_px * 0.85,
                    if *is_current { CURRENT_TEXT } else { DIM },
                    false,
                );
            }
            let text_w = (rect.x + rect.w as i32 - text_x - 10 - right_w).max(10) as f32;
            let label = ellipsize(name, row_px, text_w);
            draw_ttf(
                frame,
                w,
                h,
                text_x,
                y,
                row_h,
                &label,
                row_px,
                if *is_current { CURRENT_TEXT } else { TEXT },
                *is_current,
            );
        }

        // Clip fractional rows under header/footer.
        let restore = |frame: &mut [u32], saved: &[u32], y0: i32| {
            let strip_w = rect.w as usize;
            for (i, chunk) in saved.chunks(strip_w.max(1)).enumerate() {
                let yy = y0 + i as i32;
                if yy < 0 || yy >= h as i32 {
                    continue;
                }
                let start = yy as usize * w + rect.x.max(0) as usize;
                let end = (start + chunk.len()).min(frame.len());
                if start < end {
                    frame[start..end].copy_from_slice(&chunk[..end - start]);
                }
            }
        };
        restore(frame, &saved_top, rect.y);
        restore(frame, &saved_bottom, footer.y);

        // Thin scrollbar.
        if list.len() > rows && rows > 0 {
            let track = Rect {
                x: rect.x + rect.w as i32 - 5,
                y: body_top + 2,
                w: 2,
                h: (footer.y - body_top - 4).max(1) as u32,
            };
            fill_rect(frame, w, h, track, 0x00292929);
            let thumb_h = ((track.h as usize * rows) / list.len()).max(12) as u32;
            let max_scroll = list.len().saturating_sub(rows);
            let offset = if max_scroll == 0 {
                0
            } else {
                ((track.h as usize).saturating_sub(thumb_h as usize) as f32
                    * (scroll_px / row_h as f32)
                    / max_scroll as f32) as u32
            };
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: track.x,
                    y: track.y + offset as i32,
                    w: 2,
                    h: thumb_h.min(track.h),
                },
                0x006d6d6d,
            );
        }

        // Footer toolbar.
        let foot_px = (13.0 * scale).clamp(11.0, 19.0);
        for (btn, hit, label) in Self::footer_controls(rect, scale) {
            let hot = inside(btn);
            if hit == PlaylistHit::SearchToggle {
                fill_rect(
                    frame,
                    w,
                    h,
                    btn,
                    if self.search_focus {
                        0x003a3a3a
                    } else {
                        0x00222222
                    },
                );
                let text = if self.search.is_empty() {
                    if self.search_focus {
                        "Search…|".to_string()
                    } else {
                        "Search".to_string()
                    }
                } else if self.search_focus {
                    format!("{}|", self.search)
                } else {
                    self.search.clone()
                };
                let text = ellipsize(&text, foot_px, (btn.w as i32 - 12).max(8) as f32);
                draw_ttf(
                    frame,
                    w,
                    h,
                    btn.x + 6,
                    btn.y,
                    btn.h as i32,
                    &text,
                    foot_px,
                    if self.search.is_empty() { DIM } else { TEXT },
                    false,
                );
                continue;
            }
            let enabled = self.tab == PanelTab::Playlist || hit == PlaylistHit::Add;
            fill_rect(
                frame,
                w,
                h,
                btn,
                if hot && enabled { HOVER } else { 0x00333333 },
            );
            if label == "▲" || label == "▼" {
                // Font has no triangle glyphs; draw the shape.
                let cx = btn.x + btn.w as i32 / 2;
                let cy = btn.y + btn.h as i32 / 2;
                let color = if enabled && hot { TEXT } else { DIM };
                for i in 0..5 {
                    let half = if label == "▲" { i } else { 4 - i };
                    let yy = if label == "▲" {
                        cy + 3 - i
                    } else {
                        cy - 3 + i
                    };
                    fill_rect(
                        frame,
                        w,
                        h,
                        Rect {
                            x: cx - half,
                            y: yy,
                            w: (half * 2 + 1) as u32,
                            h: 1,
                        },
                        color,
                    );
                }
                continue;
            }
            let tw = measure_text(label, foot_px) as i32;
            draw_ttf(
                frame,
                w,
                h,
                btn.x + ((btn.w as i32 - tw) / 2).max(2),
                btn.y,
                btn.h as i32,
                label,
                foot_px,
                if enabled && hot { TEXT } else { DIM },
                false,
            );
        }

        // Hover tooltip with the full path, like the original.
        if let Some((text, px, py)) = tooltip {
            let tip_px = (13.0 * scale).clamp(11.0, 18.0);
            let tw = (measure_text(&text, tip_px) as i32 + 16).min(width as i32 - 8);
            let th = (24.0 * scale) as i32;
            let tx = (px + 14).min(width as i32 - tw - 4).max(2);
            let ty = (py + 18).min(height as i32 - th - 4).max(2);
            let tip = Rect {
                x: tx,
                y: ty,
                w: tw as u32,
                h: th as u32,
            };
            fill_rect(frame, w, h, tip, 0x00f5f5f5);
            let text = ellipsize(&text, tip_px, (tw - 12).max(8) as f32);
            draw_ttf(
                frame,
                w,
                h,
                tx + 8,
                ty,
                th,
                &text,
                tip_px,
                0x00222222,
                false,
            );
        }
    }
}

/// Small colored row icons drawn in code (folder/drive/music/video/file).
fn draw_icon(frame: &mut [u32], w: usize, h: usize, x: i32, y: i32, kind: EntryKind, scale: f32) {
    let s = scale.clamp(0.8, 1.6);
    let iw = (16.0 * s) as i32;
    let ih = (13.0 * s) as i32;
    match kind {
        EntryKind::Folder | EntryKind::Parent => {
            // Folder tab + body.
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x,
                    y: y + 1,
                    w: (iw / 2) as u32,
                    h: 3,
                },
                FOLDER,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x,
                    y: y + 3,
                    w: iw as u32,
                    h: (ih - 3) as u32,
                },
                FOLDER,
            );
        }
        EntryKind::Drive => {
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x,
                    y: y + 2,
                    w: iw as u32,
                    h: (ih - 4) as u32,
                },
                0x008a8a8a,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw - 4,
                    y: y + ih - 5,
                    w: 2,
                    h: 2,
                },
                ACCENT,
            );
        }
        EntryKind::Music => {
            // Note: stem + flag + head, drawn (font lacks the glyph).
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw - 4,
                    y,
                    w: 2,
                    h: ih as u32,
                },
                FOLDER_BLUE,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw - 4,
                    y,
                    w: 5,
                    h: 3,
                },
                FOLDER_BLUE,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw - 9,
                    y: y + ih - 4,
                    w: 6,
                    h: 4,
                },
                FOLDER_BLUE,
            );
        }
        EntryKind::Video | EntryKind::File => {
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x,
                    y: y + 1,
                    w: iw as u32,
                    h: (ih - 2) as u32,
                },
                0x003a3a3a,
            );
            // Play triangle.
            for i in 0..5 {
                fill_rect(
                    frame,
                    w,
                    h,
                    Rect {
                        x: x + 5 + i,
                        y: y + 3 + i,
                        w: 1,
                        h: (9 - i * 2).max(1) as u32,
                    },
                    FOLDER_BLUE,
                );
            }
        }
        EntryKind::Network => {
            // Globe: ring + meridian, drawn.
            let r = ih / 2;
            for dy in -r..=r {
                let half = ((r * r - dy * dy) as f32).sqrt() as i32;
                fill_rect(
                    frame,
                    w,
                    h,
                    Rect {
                        x: x + iw / 2 - half,
                        y: y + r + dy,
                        w: 1,
                        h: 1,
                    },
                    FOLDER_BLUE,
                );
                fill_rect(
                    frame,
                    w,
                    h,
                    Rect {
                        x: x + iw / 2 + half,
                        y: y + r + dy,
                        w: 1,
                        h: 1,
                    },
                    FOLDER_BLUE,
                );
            }
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw / 2,
                    y,
                    w: 1,
                    h: ih as u32,
                },
                FOLDER_BLUE,
            );
            fill_rect(
                frame,
                w,
                h,
                Rect {
                    x: x + iw / 2 - r,
                    y: y + r,
                    w: iw as u32,
                    h: 1,
                },
                FOLDER_BLUE,
            );
        }
    }
}

fn is_media_file(path: &std::path::Path) -> bool {
    const EXTS: &[&str] = &[
        "mkv", "mp4", "avi", "mov", "webm", "mp3", "flac", "wav", "ogg", "m4a", "ts", "wmv", "mpg",
        "mpeg", "m4v", "aac", "opus",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> (Playlist, Rect) {
        let mut playlist = Playlist::default();
        playlist.set_items(
            &[
                "/tmp/a.mkv".into(),
                "/tmp/b.mkv".into(),
                "/tmp/c.mkv".into(),
            ],
            1,
        );
        playlist.toggle();
        let rect = Rect {
            x: 100,
            y: 100,
            w: 330,
            h: 500,
        };
        (playlist, rect)
    }

    #[test]
    fn playlist_hit_maps_visible_rows() {
        let (mut playlist, rect) = panel();
        let header = Playlist::header_h(1.0);
        let row_h = Playlist::row_h(1.0);
        assert_eq!(
            playlist.hit(rect, 160.0, (rect.y + header + 4) as f64, 1.0),
            Some(PlaylistHit::Item(0))
        );
        assert_eq!(
            playlist.hit(rect, 160.0, (rect.y + header + row_h + 4) as f64, 1.0),
            Some(PlaylistHit::Item(1))
        );
    }

    #[test]
    fn playlist_close_button_is_hit_in_the_header() {
        let (mut playlist, rect) = panel();
        let close = Playlist::close_rect(rect, 1.0);
        let x = (close.x + close.w as i32 / 2) as f64;
        let y = (close.y + close.h as i32 / 2) as f64;
        assert_eq!(playlist.hit(rect, x, y, 1.0), Some(PlaylistHit::Close));
    }

    #[test]
    fn playlist_footer_buttons_are_hit() {
        let (mut playlist, rect) = panel();
        let footer_y = rect.y + rect.h as i32 - Playlist::footer_h(1.0);
        // ADD is the third footer control.
        let controls = Playlist::footer_controls(rect, 1.0);
        let add = controls
            .iter()
            .find(|(_, hit, _)| *hit == PlaylistHit::Add)
            .unwrap()
            .0;
        assert_eq!(
            playlist.hit(rect, (add.x + 4) as f64, (footer_y + 10) as f64, 1.0),
            Some(PlaylistHit::Add)
        );
        let sort = controls
            .iter()
            .find(|(_, hit, _)| *hit == PlaylistHit::Sort)
            .unwrap()
            .0;
        assert_eq!(
            playlist.hit(rect, (sort.x + 4) as f64, (footer_y + 10) as f64, 1.0),
            Some(PlaylistHit::Sort)
        );
    }

    #[test]
    fn browser_tab_switch_and_entries() {
        let (mut playlist, rect) = panel();
        // Click Browser top tab.
        let tabs = Playlist::top_tabs(rect, 1.0);
        let browser = tabs[0].0;
        playlist.hit(rect, (browser.x + 10) as f64, (browser.y + 10) as f64, 1.0);
        assert_eq!(playlist.tab, PanelTab::Browser);
        assert!(!playlist.browser_entries().is_empty());
        let header = Playlist::header_h(1.0);
        assert_eq!(
            playlist.hit(rect, 160.0, (rect.y + header + 4) as f64, 1.0),
            Some(PlaylistHit::BrowserItem(0))
        );
    }

    #[test]
    fn search_filters_playlist() {
        let (mut playlist, _rect) = panel();
        playlist.search_focus = true;
        playlist.search_push('b');
        assert_eq!(playlist.visible_items(), vec![1]);
        playlist.search_escape();
        assert_eq!(playlist.visible_items().len(), 3);
    }

    #[test]
    fn single_click_selects_without_changing_current() {
        let (mut playlist, rect) = panel();
        let header = Playlist::header_h(1.0);
        let hit = playlist.hit(rect, 160.0, (rect.y + header + 4) as f64, 1.0);
        assert_eq!(hit, Some(PlaylistHit::Item(0)));
        assert_eq!(playlist.selected, Some(0));
        assert_eq!(playlist.current, 1);
    }

    #[test]
    fn smooth_scroll_eases_in_pixels() {
        let (mut playlist, rect) = panel();
        playlist.set_items(
            &(0..40).map(|i| format!("/tmp/{i}.mkv")).collect::<Vec<_>>(),
            0,
        );
        playlist.scroll_by(-1.0, rect, 1.0);
        assert!(playlist.scroll_target_px > 0.0);
        assert_eq!(playlist.scroll_px, 0.0);
        let mut frames = 0;
        while playlist.tick() && frames < 60 {
            frames += 1;
        }
        assert!(
            frames > 3,
            "scroll should animate over frames, got {frames}"
        );
        assert!((playlist.scroll_px - playlist.scroll_target_px).abs() < 0.6);
    }

    #[test]
    fn watched_marker_draws_without_panic() {
        let (mut playlist, rect) = panel();
        playlist.set_watched(vec![
            Some((754_000, 1_306_000, false)),
            None,
            Some((0, 0, true)),
        ]);
        let mut frame = vec![0u32; 800 * 700];
        playlist.draw(&mut frame, 800, 700, rect, 1.0, Some((200.0, 200.0)));
        assert!(frame.iter().any(|&px| px == CURRENT_TEXT));
    }

    #[test]
    fn playlist_wheel_scrolls_without_passing_the_end() {
        let (mut playlist, rect) = panel();
        playlist.scroll_by(-1.0, rect, 1.0);
        assert!(playlist.scroll <= 3);
        for _ in 0..20 {
            playlist.scroll_by(-1.0, rect, 1.0);
        }
        assert!(playlist.scroll <= 3);
    }

    #[test]
    fn this_pc_remembers_navigation_across_tab_switches() {
        let (mut playlist, rect) = panel();
        let subs = playlist.sub_tabs(rect, 1.0);
        let click = |pl: &mut Playlist, action: usize| {
            let r = subs.iter().find(|(_, _, a)| *a == action).unwrap().0;
            pl.hit(rect, (r.x + 4) as f64, (r.y + 4) as f64, 1.0);
        };
        // This PC -> navigate deep, scroll a little, select a row.
        click(&mut playlist, 1);
        playlist.browser_dir = Some(PathBuf::from("/media/master/EXTERNAL_USB/Movies"));
        playlist.browser_scroll_px = 42.0;
        playlist.browser_scroll_target_px = 42.0;
        playlist.browser_selected = Some(2);
        // Default -> back to This PC: path/scroll/selection survive.
        click(&mut playlist, 0);
        assert_eq!(playlist.tab, PanelTab::Playlist);
        click(&mut playlist, 1);
        assert_eq!(playlist.tab, PanelTab::Browser);
        assert_eq!(
            playlist.browser_dir.as_deref(),
            Some(std::path::Path::new("/media/master/EXTERNAL_USB/Movies"))
        );
        assert_eq!(playlist.browser_scroll_px, 42.0);
        assert_eq!(playlist.browser_selected, Some(2));
        // Panel close/open in the same session keeps it too.
        playlist.close();
        playlist.toggle();
        assert_eq!(
            playlist.browser_dir.as_deref(),
            Some(std::path::Path::new("/media/master/EXTERNAL_USB/Movies"))
        );
    }
}
