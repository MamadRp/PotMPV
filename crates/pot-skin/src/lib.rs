//! PotMPV `.dsf` skin support.
//!
//! A `.dsf` is a ZIP archive containing layout XML (with a small
//! `#include` / `#if` preprocessor), PNG/BMP spritesheets and string
//! tables. This crate reads the package, expands a layout, parses it into
//! widgets, and composites the skin chrome plus the video rectangle into
//! packed RGB frames for the player window.
//!
//! The renderer covers the layout model used by PotMPV's default skin:
//! `MainSkinArea`, docked `Static` bars, `Button`/`Image` sprites cut from a
//! shared atlas, `Slider` widgets (seek/volume), and the
//! `Contain='CMD_VIDEO_WINDOW'` cut-out. It also exposes a tiny text
//! renderer and hit-testing so the player can drive the skin with a mouse.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;
use zip::ZipArchive;

#[derive(Debug, Clone)]
pub struct SkinPackage {
    files: BTreeMap<String, Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct SkinVars {
    pub skin_type: String,
    pub skin_name: String,
    values: BTreeMap<String, String>,
}

impl SkinVars {
    pub fn new(skin_type: impl Into<String>, skin_name: impl Into<String>) -> Self {
        Self {
            skin_type: skin_type.into(),
            skin_name: skin_name.into(),
            values: BTreeMap::new(),
        }
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.values.insert(key.into(), value.into());
        self
    }

    pub fn for_layout(layout: &str) -> Self {
        let stem = layout
            .rsplit('/')
            .next()
            .unwrap_or(layout)
            .trim_end_matches(".xml");
        let name = stem.trim_end_matches("Skin");
        Self::new("Video", if name.is_empty() { stem } else { name })
    }

    fn get(&self, key: &str) -> Option<&str> {
        match key {
            "SkinType" => Some(&self.skin_type),
            "SkinName" => Some(&self.skin_name),
            other => self.values.get(other).map(String::as_str),
        }
    }
}

impl SkinPackage {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("cannot open skin: {e}"))?;
        Self::from_reader(file)
    }

    pub fn from_reader<R: Read + Seek>(reader: R) -> Result<Self, String> {
        let mut archive = ZipArchive::new(reader).map_err(|e| format!("invalid skin ZIP: {e}"))?;
        let mut files = BTreeMap::new();
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| format!("skin entry {index}: {e}"))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().to_string();
            let mut buffer = Vec::with_capacity(entry.size() as usize);
            entry
                .read_to_end(&mut buffer)
                .map_err(|e| format!("cannot read {name}: {e}"))?;
            files.insert(name, buffer);
        }
        Ok(Self { files })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }

    pub fn text(&self, name: &str) -> Result<String, String> {
        let bytes = self
            .get(name)
            .ok_or_else(|| format!("skin entry not found: {name}"))?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn layouts(&self) -> Vec<&str> {
        self.files
            .keys()
            .filter(|name| name.to_ascii_lowercase().ends_with(".xml"))
            .map(String::as_str)
            .collect()
    }

    pub fn images(&self) -> Vec<&str> {
        self.files
            .keys()
            .filter(|name| {
                let lower = name.to_ascii_lowercase();
                lower.ends_with(".png")
                    || lower.ends_with(".bmp")
                    || lower.ends_with(".jpg")
                    || lower.ends_with(".jpeg")
            })
            .map(String::as_str)
            .collect()
    }

    /// Expand `#include` / `#if` / `#else` / `#endif` in one layout.
    pub fn expand(&self, entry: &str, vars: &SkinVars) -> Result<String, String> {
        let mut out = String::new();
        self.expand_inner(entry, vars, 0, &mut out)?;
        Ok(out)
    }

    fn expand_inner(
        &self,
        entry: &str,
        vars: &SkinVars,
        depth: usize,
        out: &mut String,
    ) -> Result<(), String> {
        if depth > 32 {
            return Err(format!("include depth exceeded while expanding {entry}"));
        }
        let source = self.text(entry)?;
        let source = source.trim_start_matches('\u{feff}');
        let mut frames: Vec<(bool, bool)> = Vec::new();

        for raw_line in source.lines() {
            let line = raw_line.trim().trim_start_matches('\u{feff}');
            let active = frames.iter().all(|(cond, in_else)| *cond != *in_else);

            if let Some(rest) = line.strip_prefix("#if<") {
                let expr = rest
                    .strip_suffix('>')
                    .ok_or_else(|| format!("malformed #if: {raw_line}"))?;
                frames.push((eval_condition(expr, vars), false));
                continue;
            }
            if line == "#else" {
                if let Some(frame) = frames.last_mut() {
                    frame.1 = true;
                }
                continue;
            }
            if line == "#endif" {
                frames.pop();
                continue;
            }
            if !active {
                continue;
            }
            if let Some(rest) = line.strip_prefix("#include<") {
                let inner = rest
                    .strip_suffix('>')
                    .ok_or_else(|| format!("malformed #include: {raw_line}"))?;
                let mut parts = inner.split_whitespace();
                let target = parts
                    .next()
                    .ok_or_else(|| format!("malformed #include: {raw_line}"))?;
                let mut include_vars = vars.clone();
                for assignment in parts {
                    if let Some((key, value)) = assignment.split_once('=') {
                        include_vars = include_vars.with(key.trim_start_matches('#'), value);
                    }
                }
                self.expand_inner(&target.replace('\\', "/"), &include_vars, depth + 1, out)?;
                continue;
            }
            out.push_str(raw_line);
            out.push('\n');
        }
        Ok(())
    }

    /// Write every entry to `dir` (used by `pot skin-info --extract`).
    pub fn extract(&self, dir: &Path) -> Result<usize, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let mut written = 0;
        for (name, bytes) in &self.files {
            let target = dir.join(name.replace('\\', "/"));
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            let mut file = File::create(&target)
                .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
            file.write_all(bytes)
                .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
            written += 1;
        }
        Ok(written)
    }
}

pub fn eval_condition(expr: &str, vars: &SkinVars) -> bool {
    let expr = expr.trim();
    for (needle, equal) in [("==", true), ("!=", false)] {
        if let Some((key, value)) = expr.split_once(needle) {
            let actual = vars.get(key.trim()).unwrap_or_default();
            let matches = actual.trim().eq_ignore_ascii_case(value.trim());
            return if equal { matches } else { !matches };
        }
    }
    match vars.get(expr) {
        Some(value) => !value.is_empty() && !value.eq_ignore_ascii_case("false"),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Layout model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Node {
    name: String,
    attrs: BTreeMap<String, String>,
    children: Vec<Node>,
}

fn parse_xml(xml: &str) -> Result<Node, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut stack = vec![Node::default()];
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let mut node = Node {
                    name: String::from_utf8_lossy(e.name().as_ref()).into_owned(),
                    ..Default::default()
                };
                for attr in e.attributes().flatten() {
                    let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let value = attr
                        .unescape_value()
                        .map(|v| v.into_owned())
                        .unwrap_or_default();
                    node.attrs.insert(key, value);
                }
                stack.push(node);
            }
            Ok(Event::Empty(e)) => {
                let mut node = Node {
                    name: String::from_utf8_lossy(e.name().as_ref()).into_owned(),
                    ..Default::default()
                };
                for attr in e.attributes().flatten() {
                    let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let value = attr
                        .unescape_value()
                        .map(|v| v.into_owned())
                        .unwrap_or_default();
                    node.attrs.insert(key, value);
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    let node = stack.pop().unwrap();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("skin XML: {e}")),
            _ => {}
        }
    }
    Ok(stack.pop().unwrap_or_default())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    fn right(&self) -> i32 {
        self.x + self.w as i32
    }
    fn bottom(&self) -> i32 {
        self.y + self.h as i32
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Seek,
    Volume,
    Other,
}

#[derive(Debug, Clone)]
struct SliderSpec {
    back_src: Rect,
    /// AltImage sprite: PotMPV draws this over the back rail for the
    /// downloaded/buffered portion (stock skin: solid #444, 2px tall).
    alt_src: Option<Rect>,
    thumb_src: Rect,
    thumb_w: u32,
    thumb_h: u32,
    kind: SliderKind,
}

/// A text slot the player fills at runtime (time, codec, audio channels).
/// PotMPV skins declare these as `<Label CmdID='...'>`; the colour is
/// sampled from the skin's palette image at `ColorX`/`ColorY`.
#[derive(Debug, Clone)]
struct LabelSpec {
    text: Option<String>,
    font_size: u32,
    color_x: u32,
    color_y: u32,
    hori: i32,
    vert: i32,
}

#[derive(Debug, Clone)]
struct Widget {
    name: String,
    image: Option<String>,
    src: Rect,
    align: String,
    margins: [i32; 4], // left, right, top, bottom
    size: Option<(u32, u32)>,
    children: Vec<Widget>,
    contain_video: bool,
    cmd: Option<String>,
    slider: Option<SliderSpec>,
    label: Option<LabelSpec>,
    hidden: bool,
    /// `VisParentMinWidth`: shown only when the parent is at least this wide.
    min_parent_width: u32,
    /// `Alignment='5'`: centred vertically inside its bar.
    centered: bool,
}

impl Widget {
    fn width(&self) -> u32 {
        self.size
            .map(|s| s.0)
            .filter(|w| *w > 0)
            .unwrap_or(self.src.w)
    }

    fn height(&self) -> u32 {
        self.size
            .map(|s| s.1)
            .filter(|h| *h > 0)
            .unwrap_or(self.src.h)
    }

    fn is_dock(&self) -> Option<&'static str> {
        match self.align.to_ascii_lowercase().as_str() {
            "top" => Some("top"),
            "bottom" => Some("bottom"),
            "left" => Some("left"),
            "right" => Some("right"),
            "client" => Some("client"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkinLayout {
    pub background: Option<String>,
    pub width_limit: Option<u32>,
    pub height_limit: Option<u32>,
    widgets: Vec<Widget>,
    video_contain: bool,
    pause_button: Option<(String, Rect)>,
}

impl SkinLayout {
    pub fn parse(xml: &str) -> Result<Self, String> {
        let root = parse_xml(xml)?;
        let area = find_main_area(&root).ok_or_else(|| "layout has no MainSkinArea".to_string())?;
        let background = area.attrs.get("Image").cloned();
        let width_limit = num(area.attrs.get("WidthLimit"));
        let height_limit = num(area.attrs.get("HeightLimit"));
        let mut widgets = Vec::new();
        for child in &area.children {
            if let Some(widget) = parse_widget(child, &background) {
                if matches!(
                    widget.name.to_ascii_lowercase().as_str(),
                    "control" | "imagereplace" | "layoutgroup"
                ) && widget.image.is_none()
                    && widget.cmd.is_none()
                    && widget.slider.is_none()
                {
                    widgets.extend(widget.children);
                } else {
                    widgets.push(widget);
                }
            }
        }
        let mut video_contain = false;
        find_video(&widgets, &mut video_contain);
        let pause_button = find_command(&widgets, "CMD_MEDIA_PAUSE")
            .and_then(|w| w.image.clone().map(|image| (image, w.src)));
        Ok(Self {
            background,
            width_limit,
            height_limit,
            widgets,
            video_contain,
            pause_button,
        })
    }

    pub fn has_video_rect(&self) -> bool {
        self.video_contain
    }
}

fn find_main_area<'a>(node: &'a Node) -> Option<&'a Node> {
    // Prefer the exact `MainSkinArea`; skins also contain
    // `MainSkinAreaOscFrame` / `MainSkinAreaOscInside` helper variants.
    fn collect<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
        if node.name == "MainSkinArea" && node.attrs.contains_key("Image") {
            out.push(node);
        }
        for child in &node.children {
            collect(child, out);
        }
    }
    let mut exact = Vec::new();
    collect(node, &mut exact);
    if let Some(first) = exact.first() {
        return Some(first);
    }
    fn collect_prefix<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
        if node.name.starts_with("MainSkinArea") && node.attrs.contains_key("Image") {
            out.push(node);
        }
        for child in &node.children {
            collect_prefix(child, out);
        }
    }
    let mut any = Vec::new();
    collect_prefix(node, &mut any);
    any.first().copied()
}

fn parse_widget(node: &Node, inherited_image: &Option<String>) -> Option<Widget> {
    let name = node.name.clone();
    let lower = name.to_ascii_lowercase();
    if lower == "skin" {
        return None;
    }
    let is_label = lower == "label";
    let own_image = if is_label {
        None
    } else {
        node.attrs.get("Image").cloned()
    };
    let container = matches!(lower.as_str(), "control" | "imagereplace" | "layoutgroup");
    let image = own_image.clone().or_else(|| {
        if container || is_label {
            None
        } else {
            inherited_image.clone()
        }
    });
    let mut src = Rect::default();
    if let (Some(w), Some(h)) = (
        num(node.attrs.get("ImageWidth")),
        num(node.attrs.get("ImageHeight")),
    ) {
        src = Rect {
            x: num(node.attrs.get("ImageLeft")).unwrap_or(0) as i32,
            y: num(node.attrs.get("ImageTop")).unwrap_or(0) as i32,
            w,
            h,
        };
    } else if node.attrs.contains_key("ImageLeft") || node.attrs.contains_key("ImageTop") {
        // Sprites such as the mute button give only an origin: the cut-out
        // has the widget's own size.
        if let (Some(w), Some(h)) = (num(node.attrs.get("Width")), num(node.attrs.get("Height"))) {
            src = Rect {
                x: num(node.attrs.get("ImageLeft")).unwrap_or(0) as i32,
                y: num(node.attrs.get("ImageTop")).unwrap_or(0) as i32,
                w,
                h,
            };
        }
    }
    let width = num(node.attrs.get("Width"));
    let height = num(node.attrs.get("Height"));
    let size = match (width, height) {
        (Some(w), Some(h)) => Some((w, h)),
        (Some(w), None) => Some((w, src.h)),
        (None, Some(h)) => Some((src.w, h)),
        _ => None,
    };
    let margins = [
        num(node.attrs.get("LeftMargin")).unwrap_or(0) as i32,
        num(node.attrs.get("RightMargin")).unwrap_or(0) as i32,
        num(node.attrs.get("TopMargin")).unwrap_or(0) as i32,
        num(node.attrs.get("BottomMargin")).unwrap_or(0) as i32,
    ];
    let contain_video = node
        .attrs
        .get("Contain")
        .map(|c| c.eq_ignore_ascii_case("CMD_VIDEO_WINDOW"))
        .unwrap_or(false);
    let contain = node.attrs.get("Contain").map(String::as_str).unwrap_or("");
    let state = node.attrs.get("State").map(String::as_str).unwrap_or("");
    // Popups, logo placeholders and broadcast/VOD-only bars are not part of
    // the normal local-playback frame; leaving them in would dock the video
    // window behind invisible panels.
    let hidden = contain.eq_ignore_ascii_case("CMD_POPUP_WINDOW")
        || contain.contains("CMD_CHAT_PLAYLIST_BROADCAST_TOGGLE")
        || contain.contains("CMD_CAST_")
        || node
            .attrs
            .get("CmdID")
            .map_or(false, |c| c.contains("CMD_CAST_"))
        || node.attrs.contains_key("PopupTag")
        || node.attrs.contains_key("IsSplitter")
        || node.attrs.contains_key("IsLogo")
        || state.contains("CMD_WEB_VOD")
        || state.contains("CMD_BROADCAST_MODE")
        || state.contains("CMD_DEFAULT_LOGO")
        // The loading spinner (`Loding.png`) has no centring flags in the
        // stock skin and would otherwise be blitted as a crescent at (0,0).
        || state.contains("CMD_LOADING_LOGO")
        // Alternate states of one button. Until window state reaches the
        // renderer, only the default state is shown.
        || matches!(
            node.attrs.get("CmdID").map(String::as_str),
            Some("CMD_RESTORE_WINDOW" | "CMD_ATTACH_WINDOW_CLOSE")
        )
        || (node.attrs.get("CmdID").map(String::as_str) == Some("ID_ETC_NEXTONTOP")
            && node.attrs.get("AutoVisible").map(String::as_str) != Some("1"))
        // File-type badge and its separator dot: we do not fill that label,
        // so the little divider would float next to the title.
        || node.attrs.get("CmdID").map(String::as_str) == Some("CMD_FILE_TYPE_MESSAGE");
    let cmd = node.attrs.get("CmdID").cloned();
    let label = if is_label {
        Some(LabelSpec {
            text: node.attrs.get("Text").cloned(),
            font_size: num(node.attrs.get("FontSize")).unwrap_or(11).max(6),
            color_x: num(node.attrs.get("ColorX")).unwrap_or(0),
            color_y: num(node.attrs.get("ColorY")).unwrap_or(0),
            hori: num(node.attrs.get("HoriAlignment")).unwrap_or(0) as i32,
            vert: num(node.attrs.get("VertAlignment")).unwrap_or(0) as i32,
        })
    } else {
        None
    };
    let slider = if lower == "slider" {
        let kind = match cmd.as_deref() {
            Some(c) if c.contains("TIMEBAR") => SliderKind::Seek,
            Some(c) if c.contains("VOLUME") => SliderKind::Volume,
            _ => SliderKind::Other,
        };
        Some(SliderSpec {
            back_src: Rect {
                x: num(node.attrs.get("BackImageLeft")).unwrap_or(0) as i32,
                y: num(node.attrs.get("BackImageTop")).unwrap_or(0) as i32,
                w: num(node.attrs.get("ImageWidth")).unwrap_or(0),
                h: num(node.attrs.get("ImageHeight")).unwrap_or(0),
            },
            alt_src: match (
                num(node.attrs.get("AltImageLeft")),
                num(node.attrs.get("AltImageTop")),
            ) {
                (Some(x), Some(y)) => Some(Rect {
                    x: x as i32,
                    y: y as i32,
                    w: num(node.attrs.get("ImageWidth")).unwrap_or(0),
                    h: num(node.attrs.get("ImageHeight")).unwrap_or(0),
                }),
                _ => None,
            },
            thumb_src: Rect {
                x: num(node.attrs.get("ThumbImageLeft")).unwrap_or(0) as i32,
                y: num(node.attrs.get("ThumbImageTop")).unwrap_or(0) as i32,
                w: num(node.attrs.get("ThumbWidth")).unwrap_or(0),
                h: num(node.attrs.get("ThumbHeight")).unwrap_or(0),
            },
            thumb_w: num(node.attrs.get("ThumbWidth")).unwrap_or(0),
            thumb_h: num(node.attrs.get("ThumbHeight")).unwrap_or(0),
            kind,
        })
    } else {
        None
    };
    let mut children = Vec::new();
    let child_image = own_image.or_else(|| inherited_image.clone());
    for child in &node.children {
        if let Some(widget) = parse_widget(child, &child_image) {
            // Containers with no visual role are flattened into the parent.
            if matches!(
                widget.name.to_ascii_lowercase().as_str(),
                "control" | "imagereplace" | "layoutgroup"
            ) && widget.image.is_none()
                && widget.cmd.is_none()
                && widget.slider.is_none()
            {
                children.extend(widget.children);
            } else {
                children.push(widget);
            }
        }
    }
    Some(Widget {
        name,
        image,
        src,
        align: node
            .attrs
            .get("Align")
            .cloned()
            .unwrap_or_else(|| "Left".into()),
        margins,
        size,
        children,
        contain_video,
        cmd,
        slider,
        label,
        hidden,
        min_parent_width: num(node.attrs.get("VisParentMinWidth")).unwrap_or(0),
        centered: node.attrs.get("Alignment").map(String::as_str) == Some("5"),
    })
}

fn find_video(widgets: &[Widget], found: &mut bool) {
    for w in widgets {
        if w.contain_video {
            *found = true;
        }
        find_video(&w.children, found);
    }
}

fn find_command<'a>(widgets: &'a [Widget], cmd: &str) -> Option<&'a Widget> {
    for w in widgets {
        if w.cmd.as_deref() == Some(cmd) {
            return Some(w);
        }
        if let Some(found) = find_command(&w.children, cmd) {
            return Some(found);
        }
    }
    None
}

fn num(value: Option<&String>) -> Option<u32> {
    value.and_then(|v| v.trim().parse::<u32>().ok())
}

// ---------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------

/// Dynamic values drawn on top of the static skin chrome.
#[derive(Debug, Clone, PartialEq)]
pub struct SkinState {
    /// Playback position 0..1.
    pub position: f32,
    /// Volume 0..1.
    pub volume: f32,
    pub muted: bool,
    pub playing: bool,
    /// Buffered/downloaded ranges on the seek bar as (start, end)
    /// fractions 0..1 — PotMPV's faint white second bar. Local or
    /// fully downloaded files pass one full (0, 1) range; streams pass
    /// mpv's demuxer-cache-state seekable ranges.
    pub buffered: Vec<(f32, f32)>,
}

impl Default for SkinState {
    fn default() -> Self {
        Self {
            position: 0.0,
            volume: 1.0,
            muted: false,
            playing: false,
            buffered: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkinHit {
    Command(String),
    /// Seek fraction 0..1.
    Seek(f32),
    /// Volume fraction 0..1.
    Volume(f32),
}

/// A live text slot resolved from the skin layout. The colour is sampled
/// from the skin palette, so the player does not have to invent a theme.
#[derive(Debug, Clone)]
pub struct SkinLabel {
    pub cmd: String,
    pub text: Option<String>,
    pub rect: Rect,
    pub font_size: u32,
    pub color: u32,
    pub hori: i32,
    pub vert: i32,
}

#[derive(Debug, Clone)]
enum HitAction {
    Command(String),
    Seek,
    Volume,
}

#[derive(Debug, Clone)]
pub struct SkinButton {
    pub cmd: String,
    pub rect: Rect,
    pub hovered: bool,
}

#[derive(Debug, Clone)]
struct HitRegion {
    rect: Rect,
    action: HitAction,
    /// Original atlas sprite for this button (image, src, dest). The stock
    /// atlas packs four states side by side (normal, hover, pressed,
    /// disabled), each `src.w` wide, so hover is src.x + src.w.
    sprite: Option<(String, Rect, Rect)>,
}

#[derive(Debug, Clone)]
struct SliderDraw {
    rect: Rect,
    /// The rail itself: full-width, but only the sprite's real height,
    /// vertically centred inside the (often taller) hit rectangle.
    track: Rect,
    /// Sub-rectangle of the atlas holding the filled (played) sprite.
    fill_src: Rect,
    /// AltImage (buffered/downloaded) sprite, if the skin ships one.
    alt_src: Option<Rect>,
    back_src: Rect,
    thumb_image: Option<String>,
    thumb_src: Rect,
    thumb_w: u32,
    thumb_h: u32,
    kind: SliderKind,
}

/// Pre-rendered skin chrome for one window size. `render` clones it and
/// blits the video frame into the `CMD_VIDEO_WINDOW` rectangle.
pub struct SkinRenderer {
    chrome: Vec<u32>,
    width: u32,
    height: u32,
    video: Rect,
    package: SkinPackage,
    layout: SkinLayout,
    cache: HashMap<String, std::sync::Arc<image::RgbaImage>>,
    hits: Vec<HitRegion>,
    sliders: Vec<SliderDraw>,
    labels: Vec<SkinLabel>,
    play_rect: Option<Rect>,
    play_image: Option<(String, Rect)>,
    pause_image: Option<(String, Rect)>,
    stop_rect: Option<Rect>,
    fullscreen_rect: Option<Rect>,
    hover: Option<(i32, i32)>,
    /// Commands hidden at runtime (codec boxes with no real data).
    hidden_cmds: HashSet<String>,
    /// Physical pixels per skin pixel (desktop DPI scale).
    scale: f32,
    /// Inside the bottom bar: fixed original size, never DPI-scaled.
    fixed_bottom: bool,
}

/// Bottom-right option buttons removed by user order (2026-12-14): the
/// extra CC / stream / explorer / playlist-window / control-box / 360 / 3D
/// buttons were useless duplicates. Only the attach-window list
/// (hamburger) button stays in that corner.
fn is_removed_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "ID_CLOSED_CAPTION"
            | "CMD_POPUPMENU_STREAM_SELECT"
            | "CMD_POPUPMENU_VIDEO_360VR"
            | "CMD_POPUPMENU_VIDEO_3D"
            | "CMD_USE_EXPLORER"
            | "ID_PLAYLIST_WINDOW"
            | "ID_CONTROL_BOX_WINDOW"
            | "ID_EPG_EXPLORER"
            | "CMD_POPUP_USER_MENU"
            | "ID_ETC_NEXTONTOP"
    )
}

impl SkinRenderer {
    pub fn new(package: SkinPackage, layout: SkinLayout, width: u32, height: u32) -> Self {
        let mut renderer = Self {
            chrome: Vec::new(),
            width: width.max(1),
            height: height.max(1),
            video: Rect {
                x: 0,
                y: 0,
                w: width.max(1),
                h: height.max(1),
            },
            package,
            layout,
            cache: HashMap::new(),
            hits: Vec::new(),
            sliders: Vec::new(),
            labels: Vec::new(),
            play_rect: None,
            play_image: None,
            pause_image: None,
            stop_rect: None,
            fullscreen_rect: None,
            hover: None,
            hidden_cmds: HashSet::new(),
            scale: 1.0,
            fixed_bottom: false,
        };
        renderer.rebuild();
        renderer
    }

    /// Highlight the button under the pointer. The player updates this on
    /// every mouse move; the next composed frame gets a subtle overlay.
    pub fn set_hover(&mut self, position: Option<(i32, i32)>) {
        self.hover = position;
    }

    /// Hide widgets by CmdID (e.g. codec boxes with no real data behind
    /// them). Rebuilds the chrome only when the set actually changes.
    pub fn set_hidden_cmds(&mut self, cmds: &[&str]) {
        let next: HashSet<String> = cmds.iter().map(|c| c.to_string()).collect();
        if next != self.hidden_cmds {
            self.hidden_cmds = next;
            self.rebuild();
        }
    }

    /// Scale the whole skin to the desktop DPI (1.0 = 96 dpi). PotMPV's
    /// default skin is drawn for 100% Windows scaling; without this the
    /// title bar and transport buttons look tiny on a 130% desktop.
    pub fn set_scale(&mut self, scale: f32) {
        let scale = scale.clamp(0.5, 3.0);
        if (scale - self.scale).abs() > 0.01 {
            self.scale = scale;
            self.rebuild();
        }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    fn px(&self, value: u32) -> u32 {
        if self.fixed_bottom {
            return value.max(1);
        }
        ((value as f32) * self.scale).round().max(1.0) as u32
    }

    /// Like `px`, but keeps 0 as "no minimum".
    fn px_min(&self, value: u32) -> u32 {
        if self.fixed_bottom {
            return value;
        }
        (value as f32 * self.scale).round() as u32
    }

    fn mpx(&self, value: i32) -> i32 {
        if self.fixed_bottom {
            return value;
        }
        (value as f32 * self.scale).round() as i32
    }

    pub fn video_rect(&self) -> Rect {
        self.video
    }

    /// Live text slots declared by the skin (time, codec, channels).
    pub fn labels(&self) -> &[SkinLabel] {
        &self.labels
    }

    /// Command buttons with their on-screen rectangles, for vector
    /// icon overlays that stay sharp at any DPI.
    pub fn buttons(&self) -> Vec<SkinButton> {
        self.hits
            .iter()
            .filter_map(|hit| match &hit.action {
                HitAction::Command(cmd) => Some(SkinButton {
                    cmd: cmd.clone(),
                    rect: hit.rect,
                    hovered: self.hover.map_or(false, |(x, y)| hit.rect.contains(x, y)),
                }),
                _ => None,
            })
            .collect()
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if (width.max(1), height.max(1)) == (self.width, self.height) {
            return;
        }
        self.width = width.max(1);
        self.height = height.max(1);
        self.rebuild();
    }

    /// Hit-test a mouse position. Topmost widgets win, so buttons above a
    /// seekbar are found first.
    pub fn hit_test(&self, x: i32, y: i32) -> Option<SkinHit> {
        for hit in self.hits.iter().rev() {
            if !hit.rect.contains(x, y) {
                continue;
            }
            return match &hit.action {
                HitAction::Command(cmd) => Some(SkinHit::Command(cmd.clone())),
                HitAction::Seek => Some(SkinHit::Seek(
                    ((x - hit.rect.x) as f32 / hit.rect.w.max(1) as f32).clamp(0.0, 1.0),
                )),
                HitAction::Volume => Some(SkinHit::Volume(
                    ((x - hit.rect.x) as f32 / hit.rect.w.max(1) as f32).clamp(0.0, 1.0),
                )),
            };
        }
        None
    }

    /// Slider fraction for a pointer x, used while dragging: unlike
    /// `hit_test` it keeps working after the pointer leaves the slider.
    pub fn slider_fraction(&self, seek: bool, x: i32) -> Option<f32> {
        let kind = if seek {
            SliderKind::Seek
        } else {
            SliderKind::Volume
        };
        let slider = self.sliders.iter().find(|s| s.kind == kind)?;
        Some(((x - slider.rect.x) as f32 / slider.rect.w.max(1) as f32).clamp(0.0, 1.0))
    }

    fn rebuild(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut chrome = vec![0u32; w * h];
        self.hits.clear();
        self.sliders.clear();
        self.labels.clear();
        self.play_rect = None;
        self.play_image = None;
        self.stop_rect = None;
        self.fullscreen_rect = None;
        self.pause_image = self.layout.pause_button.clone();
        self.video = Rect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        let root = Rect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        let widgets = self.layout.widgets.clone();
        self.layout_children(&widgets, root, &mut chrome, false);
        self.flatten_seek_row(&mut chrome);
        // A skin with no explicit video cut-out gets the whole surface.
        if !self.layout.video_contain {
            self.video = root;
        }
        if self.video.w == 0 || self.video.h == 0 {
            self.video = root;
        }
        self.chrome = chrome;
    }

    /// The seek/volume row must be one flat surface with the transport
    /// bar below it — same background colour, no band, no frame lines —
    /// like the original. The stock skin paints the seek dock as a
    /// raised strip with dark edges; repaint the whole row with the
    /// transport bar's own colour, keep the buttons that live in the
    /// row (speaker), and redraw the slider back rails centred.
    fn flatten_seek_row(&mut self, canvas: &mut [u32]) {
        let seek_top = self.video.y + self.video.h as i32;
        let Some(transport_top) = self.play_rect.map(|r| r.y) else {
            return;
        };
        if transport_top <= seek_top || seek_top < 0 {
            return;
        }
        let (w, h) = (self.width as usize, self.height as usize);
        // Transport bar background, sampled mid-bar away from labels.
        let sample_y = (transport_top + 4).clamp(0, h as i32 - 1) as usize;
        let bg = canvas[sample_y * w + w / 2] & 0x00ff_ffff;
        // Preserve row buttons (speaker) exactly as painted.
        let saved: Vec<(Rect, Vec<u32>)> = self
            .hits
            .iter()
            .filter(|hit| {
                matches!(hit.action, HitAction::Command(_))
                    && hit.rect.y >= seek_top
                    && hit.rect.y < transport_top
            })
            .map(|hit| {
                let r = hit.rect;
                let mut px = Vec::new();
                for y in r.y.max(0)..(r.y + r.h as i32).min(h as i32) {
                    for x in r.x.max(0)..(r.x + r.w as i32).min(w as i32) {
                        px.push(canvas[y as usize * w + x as usize]);
                    }
                }
                (r, px)
            })
            .collect();
        fill_rect(
            canvas,
            w,
            h,
            Rect {
                x: 0,
                y: seek_top,
                w: self.width,
                h: (transport_top - seek_top) as u32,
            },
            bg,
        );
        for (r, px) in saved {
            let mut i = 0;
            for y in r.y.max(0)..(r.y + r.h as i32).min(h as i32) {
                for x in r.x.max(0)..(r.x + r.w as i32).min(w as i32) {
                    // Only the glyph: flat bg elsewhere.
                    let c = px[i] & 0x00ff_ffff;
                    if c != bg {
                        canvas[y as usize * w + x as usize] = c;
                    }
                    i += 1;
                }
            }
        }
        // Back rails, thin and centred in the row.
        for slider in self.sliders.clone() {
            if let Some(name) = &slider.thumb_image {
                if let Some(img) = self.image(name) {
                    draw_image_rect(canvas, w, h, &img, slider.back_src, slider.track, true);
                }
            }
        }
    }

    /// Compact bottom chrome like the original: seek row 22px,
    /// transport row 34px (stock skin docks are 25 + 40).
    fn dock_height(&self, widget: &Widget) -> u32 {
        let h = widget.height();
        if matches!(widget.is_dock(), Some("bottom")) {
            // Fixed original heights at any window size / DPI scale:
            // seek row 22px, transport row 34px, never scaled.
            if h == 40 {
                return 34;
            }
            if h == 22 || h == 25 {
                return 22;
            }
            return h;
        }
        self.px(h)
    }

    #[allow(unused_assignments)]
    fn layout_children(&mut self, widgets: &[Widget], parent: Rect, canvas: &mut [u32], fixed: bool) {
        // Widgets removed by policy, hidden at runtime (empty codec
        // boxes), and the spacer layouts that only separated removed
        // bottom-right buttons.
        let removed: Vec<bool> = widgets
            .iter()
            .map(|w| w.cmd.as_deref().is_some_and(is_removed_cmd))
            .collect();
        let skip: Vec<bool> = widgets
            .iter()
            .enumerate()
            .map(|(i, w)| {
                if removed[i]
                    || w.cmd
                        .as_deref()
                        .is_some_and(|c| self.hidden_cmds.contains(c))
                {
                    return true;
                }
                let spacer = w.name.eq_ignore_ascii_case("layout")
                    && matches!(w.is_dock(), Some("right"))
                    && w.width() <= 10;
                spacer && ((i > 0 && removed[i - 1]) || (i + 1 < widgets.len() && removed[i + 1]))
            })
            .collect();
        // Docked children reserve space; `Client` gets what is left. This is
        // how PotMPV keeps the video between the top and bottom bars.
        let mut top = 0i32;
        let mut bottom = 0i32;
        let mut left = 0i32;
        let mut right = 0i32;
        for (wi, widget) in widgets.iter().enumerate() {
            self.fixed_bottom = fixed;
            if skip[wi] || widget.hidden || parent.w < self.px_min(widget.min_parent_width) {
                continue;
            }
            let (w, h) = (
                self.px(widget.width()) as i32,
                self.dock_height(widget) as i32,
            );
            let m = [
                self.mpx(widget.margins[0]),
                self.mpx(widget.margins[1]),
                self.mpx(widget.margins[2]),
                self.mpx(widget.margins[3]),
            ];
            match widget.is_dock() {
                Some("top") => top += m[2] + h,
                Some("bottom") => bottom += m[3] + h,
                Some("left") => left += m[0] + w,
                Some("right") => right += m[1] + w,
                _ => {}
            }
        }
        let client = Rect {
            x: parent.x + left,
            y: parent.y + top,
            w: parent.w.saturating_sub((left + right).max(0) as u32).max(1),
            h: parent.h.saturating_sub((top + bottom).max(0) as u32).max(1),
        };
        if std::env::var_os("POT_DEBUG_SKIN").is_some()
            && parent.w == self.width
            && parent.h == self.height
        {
            eprintln!(
                "skin dock parent={:?} top={top} bottom={bottom} left={left} right={right} client={client:?}",
                parent
            );
        }

        let mut top_cursor = parent.y;
        let mut bottom_cursor = parent.bottom();
        let mut left_cursor = parent.x;
        let mut right_cursor = parent.right();

        for (wi, widget) in widgets.iter().enumerate() {
            self.fixed_bottom = fixed;
            if skip[wi] || widget.hidden || parent.w < self.px_min(widget.min_parent_width) {
                continue;
            }
            // The pause sprite is drawn over the play slot dynamically.
            if widget.cmd.as_deref() == Some("CMD_MEDIA_PAUSE") {
                continue;
            }
            let m = [
                self.mpx(widget.margins[0]),
                self.mpx(widget.margins[1]),
                self.mpx(widget.margins[2]),
                self.mpx(widget.margins[3]),
            ];
            // Time labels show HH:MM:SS like the original; the stock
            // 50px slot was sized for MM:SS at 11px Tahoma.
            let ww = if matches!(
                widget.cmd.as_deref(),
                Some(
                    "CMD_VIDEO_OUT_HW_SW_MESSAGE"
                        | "CMD_VIDEO_CODEC_FOURCC_MESSAGE"
                        | "CMD_AUDIO_CODEC_TYPE_MESSAGE"
                        | "CMD_AUDIO_OUT_NUM_CHANNEL_MESSAGE"
                        | "ID_VIDEO_PS_SMPTE_2084"
                )
            ) && widget.name.eq_ignore_ascii_case("button")
            {
                // Compact codec boxes like the original (~46px), not the
                // stock 65px AutoSize slot.
                self.px(46)
            } else if matches!(
                widget.cmd.as_deref(),
                Some(
                    "CMD_VIDEO_OUT_HW_SW_MESSAGE"
                        | "CMD_VIDEO_CODEC_FOURCC_MESSAGE"
                        | "CMD_AUDIO_CODEC_TYPE_MESSAGE"
                        | "CMD_AUDIO_OUT_NUM_CHANNEL_MESSAGE"
                )
            ) && widget.label.is_some()
            {
                self.px(36)
            } else if matches!(
                widget.cmd.as_deref(),
                Some(
                    "CMD_CURRENTTIME_MESSAGE"
                        | "CMD_CURRENTTIME_MIN_MESSAGE"
                        | "CMD_TOTALTIME_MESSAGE"
                        | "CMD_TOTALTIME_MIN_MESSAGE"
                )
            ) {
                self.px(72)
            } else {
                self.px(widget.width())
            };
            let hh = if parent.h >= 30 && self.dock_height(widget) > parent.h {
                parent.h
            } else {
                self.dock_height(widget)
            };
            let (mut x, mut y, mut w, mut h) = (parent.x, parent.y, ww, hh);
            match widget.is_dock() {
                Some("top") => {
                    x = parent.x + m[0];
                    y = top_cursor + m[2];
                    if m[0] > 0 || m[1] > 0 {
                        w = parent.w.saturating_sub((m[0] + m[1]).max(0) as u32).max(1);
                    }
                    h = hh;
                    top_cursor = y + h as i32;
                }
                Some("bottom") => {
                    x = parent.x + m[0];
                    if m[0] > 0 || m[1] > 0 {
                        w = parent.w.saturating_sub((m[0] + m[1]).max(0) as u32).max(1);
                    }
                    h = hh;
                    y = bottom_cursor - m[3] - h as i32;
                    bottom_cursor = y;
                }
                Some("left") => {
                    x = left_cursor + m[0];
                    y = parent.y + m[2];
                    w = ww;
                    h = hh;
                    if m[2] > 0 || m[3] > 0 {
                        h = parent.h.saturating_sub((m[2] + m[3]).max(0) as u32).max(1);
                    }
                    left_cursor = x + w as i32;
                }
                Some("right") => {
                    w = ww;
                    h = hh;
                    if m[2] > 0 || m[3] > 0 {
                        h = parent.h.saturating_sub((m[2] + m[3]).max(0) as u32).max(1);
                    }
                    x = right_cursor - m[1] - w as i32;
                    y = parent.y + m[2];
                    right_cursor = x;
                }
                Some("client") => {
                    x = client.x;
                    y = client.y;
                    w = client.w;
                    h = client.h;
                }
                _ => {
                    x = parent.x + m[0];
                    y = parent.y + m[2];
                    w = ww;
                    h = hh;
                }
            }
            if widget.label.is_some() && h < self.px(8) {
                h = parent.h.max(1);
                if y == parent.y + m[2] && h > parent.h {
                    h = parent.h.max(1);
                }
            }
            // Short left/right dock widgets (CC, capture, playlist, mute,
            // volume, ...) carry no Alignment flag in the stock skin. Centre
            // them vertically instead of gluing them to the top edge. An
            // explicit top/bottom margin still wins.
            let short_dock = widget.label.is_none()
                && matches!(widget.is_dock(), Some("left" | "right"))
                && m[2] == 0
                && m[3] == 0
                && h < parent.h;
            if (widget.centered || short_dock) && matches!(widget.is_dock(), Some("left" | "right"))
            {
                y = parent.y + (parent.h as i32 - h as i32) / 2;
            }
            let rect = Rect { x, y, w, h };
            // PotMPV treats LeftMargin/RightMargin on a docked bar as a
            // 3-slice inset: the bar art still reaches both window edges
            // while its children stay inside the inset. Drawing the sprite
            // only at the inset left a black notch on each side.
            let full_bleed = matches!(widget.is_dock(), Some("top" | "bottom"))
                && widget.slider.is_none()
                && widget.label.is_none()
                && (m[0] > 0 || m[1] > 0);
            let paint_rect = if full_bleed {
                Rect {
                    x: parent.x,
                    y,
                    w: parent.w.max(1),
                    h,
                }
            } else {
                rect
            };
            self.draw_widget(widget, rect, paint_rect, canvas);
            if !widget.children.is_empty() {
                // Children sit tight to the window edges, like the
                // original: the bar margins are a 3-slice inset for the
                // art, not padding for the controls.
                let child_parent = if full_bleed { paint_rect } else { rect };
                self.layout_children(&widget.children, child_parent, canvas, fixed || matches!(widget.is_dock(), Some("bottom")));
            }
        }
    }

    fn draw_widget(&mut self, widget: &Widget, rect: Rect, paint_rect: Rect, canvas: &mut [u32]) {
        // `<Layout>` is invisible spacing. The parser gives spacers the
        // parent's background image as a fallback, so painting them drew
        // one-pixel-high slivers (the two dashes before the title).
        if widget.name.eq_ignore_ascii_case("layout") {
            return;
        }
        if std::env::var_os("POT_DEBUG_SKIN").is_some() {
            if widget.contain_video {
                eprintln!("skin: video rect={rect:?}");
            }
            if let Some(cmd) = widget.cmd.as_deref().filter(|c| !c.is_empty()) {
                eprintln!("skin: cmd={cmd} rect={rect:?}");
            }
            if let Some(slider) = &widget.slider {
                if slider.kind != SliderKind::Other {
                    eprintln!("skin: slider {:?} rect={rect:?}", slider.kind);
                }
            }
        }
        if widget.contain_video {
            self.video = rect;
        }
        if let Some(spec) = &widget.label {
            let color = self
                .image("Main.png")
                .and_then(|img| {
                    let (x, y) = (spec.color_x, spec.color_y);
                    (x < img.width() && y < img.height()).then(|| {
                        let p = img.get_pixel(x, y).0;
                        ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32
                    })
                })
                .unwrap_or(0x00f0f0f0);
            self.labels.push(SkinLabel {
                cmd: widget.cmd.clone().unwrap_or_default(),
                text: spec.text.clone(),
                rect,
                font_size: self.px(spec.font_size),
                color,
                hori: spec.hori,
                vert: spec.vert,
            });
        }
        if let Some(slider) = &widget.slider {
            if slider.kind != SliderKind::Other {
                // The atlas cell is 10px tall while the control bar is
                // taller; stretching the cell to the bar made the 2px rail
                // look thick and blurry. Keep the sprite's real height and
                // centre it instead.
                let rail_h = self.px(slider.back_src.h.max(1));
                let track = Rect {
                    x: rect.x,
                    y: rect.y + (rect.h as i32 - rail_h as i32) / 2,
                    w: rect.w,
                    h: rail_h,
                };
                if let Some(name) = &widget.image {
                    if let Some(img) = self.image(name) {
                        draw_image_rect(
                            canvas,
                            self.width as usize,
                            self.height as usize,
                            &img,
                            slider.back_src,
                            track,
                            true,
                        );
                    }
                }
            }
        } else if widget.cmd.as_deref() == Some("CMD_FULL_WINDOW") {
            draw_fullscreen_glyph(
                canvas,
                self.width as usize,
                self.height as usize,
                rect,
                0x00e6e6e6,
            );
        } else if matches!(
            widget.cmd.as_deref(),
            Some("CMD_MEDIA_PLAY" | "CMD_MEDIA_CLOSE")
        ) {
            // Transport glyphs are drawn in render_with_state (play/pause
            // depends on state, and all three need a hover colour).
        } else if let Some(name) = &widget.image {
            if let Some(img) = self.image(name) {
                draw_image_rect(
                    canvas,
                    self.width as usize,
                    self.height as usize,
                    &img,
                    widget.src,
                    paint_rect,
                    true,
                );
            }
        }
        if let Some(cmd) = &widget.cmd {
            // Only <Button> is clickable. Labels, layouts and images carry
            // CmdID as a message/visibility binding (CMD_TITLE_MESSAGE spans
            // the whole title bar, codec/time labels span the bottom bar);
            // treating those as hits painted a hover wash over the entire
            // title/seek area and blocked title-bar window dragging.
            if !cmd.is_empty()
                && !widget.contain_video
                && widget.name.eq_ignore_ascii_case("button")
            {
                self.hits.push(HitRegion {
                    rect,
                    action: HitAction::Command(cmd.clone()),
                    sprite: if matches!(
                        cmd.as_str(),
                        "CMD_MEDIA_PLAY" | "CMD_MEDIA_CLOSE" | "CMD_FULL_WINDOW"
                    ) {
                        None
                    } else {
                        widget
                            .image
                            .clone()
                            .map(|image| (image, widget.src, paint_rect))
                    },
                });
            }
            if cmd == "CMD_MEDIA_PLAY" {
                self.play_rect = Some(rect);
                self.play_image = widget.image.clone().map(|image| (image, widget.src));
            }
            if cmd == "CMD_MEDIA_CLOSE" {
                self.stop_rect = Some(rect);
            }
            if cmd == "CMD_FULL_WINDOW" {
                self.fullscreen_rect = Some(rect);
            }
        }
        if let Some(slider) = &widget.slider {
            let kind = slider.kind;
            if kind != SliderKind::Other {
                let rail_h = self.px(slider.back_src.h.max(1));
                let track = Rect {
                    x: rect.x,
                    y: rect.y + (rect.h as i32 - rail_h as i32) / 2,
                    w: rect.w,
                    h: rail_h,
                };
                self.sliders.push(SliderDraw {
                    rect,
                    track,
                    fill_src: widget.src,
                    alt_src: slider.alt_src,
                    back_src: slider.back_src,
                    thumb_image: widget.image.clone(),
                    thumb_src: slider.thumb_src,
                    thumb_w: self.px(slider.thumb_w),
                    thumb_h: self.px(slider.thumb_h),
                    kind,
                });
                // The volume rail is only ~10 px tall; make the clickable
                // area at least 18 px (centred) so it is easy to grab.
                let min_h = self.px(18);
                let hit_rect = if rect.h < min_h {
                    Rect {
                        x: rect.x,
                        y: rect.y - ((min_h - rect.h) / 2) as i32,
                        w: rect.w,
                        h: min_h,
                    }
                } else {
                    rect
                };
                self.hits.push(HitRegion {
                    sprite: None,
                    rect: hit_rect,
                    action: if kind == SliderKind::Seek {
                        HitAction::Seek
                    } else {
                        HitAction::Volume
                    },
                });
            }
        }
    }

    fn image(&mut self, name: &str) -> Option<std::sync::Arc<image::RgbaImage>> {
        if !self.cache.contains_key(name) {
            let bytes = self.package.get(name)?;
            let img = image::load_from_memory(bytes).ok()?.to_rgba8();
            self.cache
                .insert(name.to_string(), std::sync::Arc::new(img));
        }
        self.cache.get(name).cloned()
    }

    /// Compose a frame. `video` must be `video_rect().w x video_rect().h`
    /// packed pixels; it is copied into the cut-out.
    pub fn render(&mut self, video: Option<&[u32]>) -> Vec<u32> {
        self.render_with_state(video, &SkinState::default())
    }

    pub fn render_with_state(&mut self, video: Option<&[u32]>, state: &SkinState) -> Vec<u32> {
        let mut frame = self.chrome.clone();
        if let Some(px) = video {
            let r = self.video;
            let w = self.width as usize;
            for row in 0..r.h as usize {
                let y = r.y as usize + row;
                if y >= self.height as usize {
                    break;
                }
                let src_start = row * r.w as usize;
                if src_start + r.w as usize > px.len() {
                    break;
                }
                let dst_start = y * w + r.x.max(0) as usize;
                let n = (r.w as usize).min(w.saturating_sub(r.x.max(0) as usize));
                frame[dst_start..dst_start + n].copy_from_slice(&px[src_start..src_start + n]);
            }
        }
        // Dynamic play/pause glyph (the skin ships two buttons for one slot).
        let hot = |r: Rect, hover: Option<(i32, i32)>| hover.map_or(false, |(x, y)| r.contains(x, y));
        if let Some(rect) = self.play_rect {
            let color = if hot(rect, self.hover) { 0x00ffe100 } else { 0x00e6e6e6 };
            let kind = if state.playing { "pause" } else { "play" };
            draw_media_glyph(&mut frame, self.width as usize, self.height as usize, rect, kind, color);
        }
        if let Some(rect) = self.fullscreen_rect {
            if hot(rect, self.hover) {
                draw_fullscreen_glyph(&mut frame, self.width as usize, self.height as usize, rect, 0x00ffe100);
            }
        }
        if let Some(rect) = self.stop_rect {
            let color = if hot(rect, self.hover) { 0x00ffe100 } else { 0x00e6e6e6 };
            draw_media_glyph(&mut frame, self.width as usize, self.height as usize, rect, "stop", color);
        }
        // Slider progress fill + thumbs. The stock skin stores the filled and
        // empty rails as separate sprites; the filled one must be clipped to
        // the played fraction instead of stretched over the whole track.
        for slider in self.sliders.clone() {
            let frac = match slider.kind {
                SliderKind::Seek => state.position.clamp(0.0, 1.0),
                SliderKind::Volume => {
                    if state.muted {
                        0.0
                    } else {
                        state.volume.clamp(0.0, 1.0)
                    }
                }
                SliderKind::Other => continue,
            };
            // Buffered/downloaded portion, exactly like the original:
            // the skin AltImage sprite (stock: solid #444 rail) drawn
            // over the black back rail for each buffered range. Local
            // file = full grey-white track; nothing open = black track;
            // stream = grey only to the buffered amount. Played fill
            // (yellow sprite) is drawn over it below.
            if slider.kind == SliderKind::Seek {
                for &(start, end) in &state.buffered {
                    let x0 = slider.track.x
                        + (start.clamp(0.0, 1.0) * slider.track.w as f32).round() as i32;
                    let x1 = slider.track.x
                        + (end.clamp(0.0, 1.0) * slider.track.w as f32).round() as i32;
                    if x1 <= x0 {
                        continue;
                    }
                    let dest = Rect {
                        x: x0,
                        y: slider.track.y,
                        w: (x1 - x0) as u32,
                        h: slider.track.h,
                    };
                    let drew = match (slider.alt_src, &slider.thumb_image) {
                        (Some(alt), Some(name)) if alt.w > 0 => match self.image(name) {
                            Some(img) => {
                                draw_image_rect(
                                    &mut frame,
                                    self.width as usize,
                                    self.height as usize,
                                    &img,
                                    alt,
                                    dest,
                                    true,
                                );
                                true
                            }
                            None => false,
                        },
                        _ => false,
                    };
                    if !drew {
                        // Skin without AltImage: solid #444 centre rail,
                        // the stock sprite colour, 2px like the original.
                        let rail_h = self.px(2).max(1).min(slider.track.h.max(1));
                        fill_rect(
                            &mut frame,
                            self.width as usize,
                            self.height as usize,
                            Rect {
                                x: x0,
                                y: slider.track.y + (slider.track.h as i32 - rail_h as i32) / 2,
                                w: (x1 - x0) as u32,
                                h: rail_h,
                            },
                            0x444444,
                        );
                    }
                }
            }
            let fill_w = (frac * slider.track.w as f32).round() as u32;
            if fill_w > 0 && slider.fill_src.w > 0 {
                if let Some(name) = &slider.thumb_image {
                    if let Some(img) = self.image(name) {
                        draw_image_rect_clip(
                            &mut frame,
                            self.width as usize,
                            self.height as usize,
                            &img,
                            slider.fill_src,
                            slider.track,
                            fill_w,
                            true,
                        );
                    }
                }
            }
            if let Some(name) = &slider.thumb_image {
                if slider.thumb_w > 0 && slider.thumb_h > 0 {
                    let cx = slider.rect.x + (frac * slider.rect.w as f32) as i32;
                    let dest = Rect {
                        x: (cx - slider.thumb_w as i32 / 2)
                            .clamp(2, (self.width as i32 - slider.thumb_w as i32 - 2).max(2)),
                        y: slider.rect.y
                            + (slider.rect.h as i32 - slider.thumb_h as i32) / 2,
                        w: slider.thumb_w,
                        h: slider.thumb_h,
                    };
                    if let Some(img) = self.image(name) {
                        draw_image_rect(
                            &mut frame,
                            self.width as usize,
                            self.height as usize,
                            &img,
                            slider.thumb_src,
                            dest,
                            true,
                        );
                    }
                }
            }
        }
        // Hover: redraw the button with the atlas's own hover-state
        // sprite (the yellow glyph PotMPV ships in Default.dsf),
        // at native size with nearest-neighbour so it stays solid.
        if let Some((hx, hy)) = self.hover {
            for hit in self.hits.clone() {
                if !hit.rect.contains(hx, hy) {
                    continue;
                }
                let Some((name, src, dest)) = &hit.sprite else {
                    continue;
                };
                if src.w == 0 || src.w > 64 {
                    continue;
                }
                if let Some(img) = self.image(name) {
                    let hover_src = Rect {
                        x: src.x + src.w as i32,
                        ..*src
                    };
                    if hover_src.x + src.w as i32 <= img.width() as i32 {
                        draw_image_rect(
                            &mut frame,
                            self.width as usize,
                            self.height as usize,
                            &img,
                            hover_src,
                            *dest,
                            true,
                        );
                    }
                }
            }
        }
        frame
    }

    /// Save a composed frame as PNG (used by `pot skin-info --render`).
    pub fn save_png(&self, frame: &[u32], path: &Path) -> Result<(), String> {
        let mut rgba = Vec::with_capacity(frame.len() * 4);
        for &p in frame {
            rgba.push(((p >> 16) & 0xff) as u8);
            rgba.push(((p >> 8) & 0xff) as u8);
            rgba.push((p & 0xff) as u8);
            rgba.push(255);
        }
        image::save_buffer(
            path,
            &rgba,
            self.width,
            self.height,
            image::ColorType::Rgba8,
        )
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// Four outward corner brackets for the full-screen button. The skin's
/// sprite for this button renders with hooked bottom corners, so the glyph
/// is drawn directly (1px inset, 2px strokes, 4px arms).
pub fn draw_fullscreen_glyph(canvas: &mut [u32], cw: usize, ch: usize, rect: Rect, color: u32) {
    // Same unit size and centering as draw_media_glyph so the fullscreen
    // icon matches the play/pause/stop set exactly.
    let u = ((rect.h.min(rect.w) as f32 * 0.36).round() as i32).max(8);
    let cx = rect.x + rect.w as i32 / 2;
    let cy = rect.y + rect.h as i32 / 2;
    let (l, t) = (cx - u / 2, cy - u / 2);
    let (r, b) = (l + u, t + u);
    let arm = (u * 2 / 5).max(3);
    let th = (u / 7).max(2);
    let bar = |x: i32, y: i32, w: i32, h: i32| Rect { x, y, w: w as u32, h: h as u32 };
    for (hx, hy, vx, vy) in [
        (l, t, l, t),
        (r - arm, t, r - th, t),
        (l, b - th, l, b - arm),
        (r - arm, b - th, r - th, b - arm),
    ] {
        fill_rect(canvas, cw, ch, bar(hx, hy, arm, th), color);
        fill_rect(canvas, cw, ch, bar(vx, vy, th, arm), color);
    }
}

/// Transport icons drawn directly (play, pause, stop). The atlas sprites for
/// these three render crooked, so they are built from solid shapes sized
/// from the button rectangle (skin button is 41x40 at 100%).
pub fn draw_media_glyph(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    rect: Rect,
    kind: &str,
    color: u32,
) {
    let u = ((rect.h.min(rect.w) as f32 * 0.36).round() as i32).max(8);
    let cx = rect.x + rect.w as i32 / 2;
    let cy = rect.y + rect.h as i32 / 2;
    let top = cy - u / 2;
    let bar = |x: i32, y: i32, w: i32, h: i32| Rect {
        x,
        y,
        w: w.max(0) as u32,
        h: h.max(0) as u32,
    };
    match kind {
        "play" => {
            let w = u * 4 / 5 + 1;
            let left = cx - w / 2 + 1;
            for row in 0..u {
                let t = (row as f32 + 0.5) / u as f32;
                let span = ((1.0 - (2.0 * t - 1.0).abs()) * w as f32).round() as i32;
                fill_rect(canvas, cw, ch, bar(left, top + row, span.max(1), 1), color);
            }
        }
        "pause" => {
            let b = (u / 3).max(3);
            let x0 = cx - b - b / 2 - b % 2;
            fill_rect(canvas, cw, ch, bar(x0, top, b, u), color);
            fill_rect(canvas, cw, ch, bar(x0 + 2 * b, top, b, u), color);
        }
        _ => {
            let s = u * 9 / 10;
            fill_rect(canvas, cw, ch, bar(cx - s / 2, cy - s / 2, s, s), color);
        }
    }
}

fn draw_image_rect(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    img: &image::RgbaImage,
    src: Rect,
    dest: Rect,
    blend: bool,
) {
    if dest.w == 0 || dest.h == 0 {
        return;
    }
    let (iw, ih) = (img.width(), img.height());
    let sx = src.x.max(0) as u32;
    let sy = src.y.max(0) as u32;
    let sw = if src.w > 0 { src.w } else { iw };
    let sh = if src.h > 0 { src.h } else { ih };
    if sx >= iw || sy >= ih {
        return;
    }
    let sw = sw.min(iw - sx).max(1);
    let sh = sh.min(ih - sy).max(1);
    let crop = image::imageops::crop_imm(img, sx, sy, sw, sh).to_image();
    // Original atlas icons are small (13-41px); triangle resampling at
    // fractional DPI scale washed them out. Nearest keeps them solid
    // like the original. Wide bar art still gets the smooth filter.
    let filter = if sw <= 64 && sh <= 64 {
        image::imageops::FilterType::Nearest
    } else {
        image::imageops::FilterType::Triangle
    };
    let scaled = image::imageops::resize(&crop, dest.w.max(1), dest.h.max(1), filter);
    for row in 0..dest.h as usize {
        let y = dest.y + row as i32;
        if y < 0 || y >= ch as i32 {
            continue;
        }
        for col in 0..dest.w as usize {
            let x = dest.x + col as i32;
            if x < 0 || x >= cw as i32 {
                continue;
            }
            let p = scaled.get_pixel(col as u32, row as u32).0;
            let (r, g, b, a) = (p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32);
            if a == 0 {
                continue;
            }
            let idx = y as usize * cw + x as usize;
            if blend && a < 255 {
                let base = canvas[idx];
                let br = (base >> 16) & 0xff;
                let bg = (base >> 8) & 0xff;
                let bb = base & 0xff;
                let nr = (r * a + br * (255 - a)) / 255;
                let ng = (g * a + bg * (255 - a)) / 255;
                let nb = (b * a + bb * (255 - a)) / 255;
                canvas[idx] = (nr << 16) | (ng << 8) | nb;
            } else {
                canvas[idx] = (r << 16) | (g << 8) | b;
            }
        }
    }
}

/// Like [`draw_image_rect`], but only the leftmost `clip_w` destination
/// pixels are painted. The source is cropped proportionally, so a sprite is
/// revealed rather than squashed (used for slider progress fill).
fn draw_image_rect_clip(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    img: &image::RgbaImage,
    src: Rect,
    dest: Rect,
    clip_w: u32,
    blend: bool,
) {
    if dest.w == 0 || dest.h == 0 || clip_w == 0 {
        return;
    }
    let visible = clip_w.min(dest.w);
    let sw = if src.w > 0 {
        src.w as u64
    } else {
        img.width() as u64
    };
    let src_w = ((visible as u64 * sw + dest.w as u64 - 1) / dest.w as u64).max(1) as u32;
    let clipped_src = Rect {
        x: src.x,
        y: src.y,
        w: src_w,
        h: src.h,
    };
    let clipped_dest = Rect {
        x: dest.x,
        y: dest.y,
        w: visible,
        h: dest.h,
    };
    draw_image_rect(canvas, cw, ch, img, clipped_src, clipped_dest, blend);
}

// ---------------------------------------------------------------------------
// Text / primitive overlay
// ---------------------------------------------------------------------------

/// Draw a filled rectangle (clipped) in packed 0x00RRGGBB.
pub fn fill_rect(canvas: &mut [u32], cw: usize, ch: usize, rect: Rect, color: u32) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (rect.x + rect.w as i32).max(0) as usize;
    let y1 = (rect.y + rect.h as i32).max(0) as usize;
    for y in y0..y1.min(ch) {
        let row = y * cw;
        for x in x0..x1.min(cw) {
            canvas[row + x] = color;
        }
    }
}

/// Alpha-blend a rectangle over the canvas (used for hover feedback).
pub fn blend_rect(canvas: &mut [u32], cw: usize, ch: usize, rect: Rect, color: u32, alpha: u32) {
    if rect.w == 0 || rect.h == 0 || alpha == 0 {
        return;
    }
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (rect.x + rect.w as i32).max(0) as usize;
    let y1 = (rect.y + rect.h as i32).max(0) as usize;
    let a = alpha.min(255);
    let inv = 255 - a;
    let (sr, sg, sb) = ((color >> 16) & 0xff, (color >> 8) & 0xff, color & 0xff);
    for y in y0..y1.min(ch) {
        let row = y * cw;
        for x in x0..x1.min(cw) {
            let dst = canvas[row + x];
            let r = (sr * a + ((dst >> 16) & 0xff) * inv) / 255;
            let g = (sg * a + ((dst >> 8) & 0xff) * inv) / 255;
            let b = (sb * a + (dst & 0xff) * inv) / 255;
            canvas[row + x] = (r << 16) | (g << 8) | b;
        }
    }
}

/// Draw a translucent rectangle; `alpha` is 0..255.
pub fn fill_rect_alpha(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    rect: Rect,
    color: u32,
    alpha: u32,
) {
    if rect.w == 0 || rect.h == 0 || alpha == 0 {
        return;
    }
    let a = alpha.min(255);
    let cr = (color >> 16) & 0xff;
    let cg = (color >> 8) & 0xff;
    let cb = color & 0xff;
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (rect.x + rect.w as i32).max(0) as usize;
    let y1 = (rect.y + rect.h as i32).max(0) as usize;
    for y in y0..y1.min(ch) {
        let row = y * cw;
        for x in x0..x1.min(cw) {
            let base = canvas[row + x];
            let br = (base >> 16) & 0xff;
            let bg = (base >> 8) & 0xff;
            let bb = base & 0xff;
            let nr = (cr * a + br * (255 - a)) / 255;
            let ng = (cg * a + bg * (255 - a)) / 255;
            let nb = (cb * a + bb * (255 - a)) / 255;
            canvas[row + x] = (nr << 16) | (ng << 8) | nb;
        }
    }
}

/// Draw text using the built-in 8x8 font. `scale` 1 is 8 px high, 2 is
/// 16 px, and so on. Newlines move down one line.
pub fn draw_text(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    x: i32,
    y: i32,
    text: &str,
    scale: u32,
    color: u32,
) {
    use font8x8::UnicodeFonts;
    let scale = scale.max(1);
    let mut cx = x;
    let mut cy = y;
    let line_height = 8 * scale as i32 + 2;
    for ch_ in text.chars() {
        if ch_ == '\n' {
            cx = x;
            cy += line_height;
            continue;
        }
        let glyph = font8x8::BASIC_FONTS
            .get(ch_)
            .or_else(|| font8x8::BASIC_FONTS.get('?'));
        if let Some(glyph) = glyph {
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..8 {
                    if bits & (1 << col) == 0 {
                        continue;
                    }
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + (col as i32) * scale as i32 + sx as i32;
                            let py = cy + (row as i32) * scale as i32 + sy as i32;
                            if px >= 0 && py >= 0 && (px as usize) < cw && (py as usize) < ch {
                                canvas[py as usize * cw + px as usize] = color;
                            }
                        }
                    }
                }
            }
        }
        cx += 8 * scale as i32;
    }
}

/// Draw text with a one-pixel black shadow, the way PotMPV's OSD looks.
pub fn draw_text_shadow(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    x: i32,
    y: i32,
    text: &str,
    scale: u32,
    color: u32,
) {
    draw_text(canvas, cw, ch, x + 1, y + 1, text, scale, 0x000000);
    draw_text(canvas, cw, ch, x, y, text, scale, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocessor_respects_conditions() {
        let vars = SkinVars::new("Video", "Video");
        assert!(eval_condition("SkinType==Video", &vars));
        assert!(!eval_condition("SkinType==Touch", &vars));
        assert!(eval_condition("SkinType!=Touch", &vars));
    }

    #[test]
    fn layout_finds_background_and_video_rect() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png' WidthLimit='320'>
            <Control><Static Align='Top' LeftMargin='0' ImageLeft='0' ImageTop='0' ImageWidth='320' ImageHeight='40' Height='40' />
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' /></Control>
        </MainSkinArea></Skin>"#;
        let layout = SkinLayout::parse(xml).unwrap();
        assert_eq!(layout.background.as_deref(), Some("Main.png"));
        assert!(layout.has_video_rect());
        assert_eq!(layout.widgets.len(), 2);
    }

    #[test]
    fn exact_main_area_wins_over_osc_variant() {
        let xml = r#"<Skin>
            <MainSkinAreaOscFrame Image='Main.png'><Control><Static Align='Top' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='2' Height='2' /></Control></MainSkinAreaOscFrame>
            <MainSkinArea Image='Main.png'><Control><Static Align='Client' Contain='CMD_VIDEO_WINDOW' /></Control></MainSkinArea>
        </Skin>"#;
        let layout = SkinLayout::parse(xml).unwrap();
        assert!(layout.has_video_rect());
    }

    #[test]
    fn text_draws_pixels() {
        let mut px = vec![0u32; 64 * 32];
        draw_text(&mut px, 64, 32, 2, 2, "Hi", 1, 0xFFFFFF);
        assert!(px.iter().any(|p| *p != 0));
    }

    #[test]
    fn hit_test_reports_seek_fraction() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Static Align='Bottom' Height='30' LeftMargin='0' RightMargin='0' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='30'>
              <Slider Align='Client' CmdID='CMD_TIMEBAR_CTRL' ImageWidth='100' ImageHeight='10' ThumbWidth='10' ThumbHeight='10' ThumbImageLeft='0' ThumbImageTop='0' />
            </Static>
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' />
        </Control></MainSkinArea></Skin>"#;
        let layout = SkinLayout::parse(xml).unwrap();
        let mut pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        let _ = &mut pkg;
        let renderer = SkinRenderer::new(pkg, layout, 100, 100);
        assert_eq!(renderer.video_rect().h, 70);
        let hit = renderer.hit_test(5, 85).unwrap();
        assert!(matches!(hit, SkinHit::Seek(v) if (v - 0.5).abs() < 0.1));
    }

    #[test]
    fn buffered_range_draws_grey_track_over_black() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Static Align='Bottom' Height='30' LeftMargin='0' RightMargin='0' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='30'>
              <Slider Align='Client' CmdID='CMD_TIMEBAR_CTRL' ImageWidth='100' ImageHeight='10' ThumbWidth='2' ThumbHeight='2' ThumbImageLeft='0' ThumbImageTop='0' />
            </Static>
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' />
        </Control></MainSkinArea></Skin>"#;
        let layout = SkinLayout::parse(xml).unwrap();
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        let mut renderer = SkinRenderer::new(pkg, layout, 100, 100);
        let state = SkinState {
            buffered: vec![(0.0, 0.5)],
            ..SkinState::default()
        };
        let frame = renderer.render_with_state(None, &state);
        let frame = &frame;
        let bright = |x0: usize, x1: usize| {
            (70..100)
                .flat_map(|y| (x0..x1).map(move |x| frame[y * 100 + x] & 0xff))
                .max()
                .unwrap_or(0)
        };
        assert!(
            bright(0, 4) > bright(6, 10) + 20,
            "buffered half must be visibly lighter: {} vs {}",
            bright(0, 4),
            bright(6, 10)
        );
    }

    fn zip_png(img: image::RgbaImage) -> Vec<u8> {
        use std::io::Write;
        let mut out = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("Main.png", opts).unwrap();
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            zip.write_all(&png).unwrap();
            zip.finish().unwrap();
        }
        out
    }

    fn zip_bytes() -> Vec<u8> {
        zip_png(image::RgbaImage::from_pixel(
            10,
            30,
            image::Rgba([20, 20, 20, 255]),
        ))
    }

    fn one_bar(body: &str) -> SkinRenderer {
        let xml = format!("<Skin><MainSkinArea Image='Main.png'><Control><Static Align='Bottom' Height='30' Width='100' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='30'>{body}</Static><Static Align='Client' Contain='CMD_VIDEO_WINDOW' /></Control></MainSkinArea></Skin>");
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        SkinRenderer::new(pkg, SkinLayout::parse(&xml).unwrap(), 100, 100)
    }

    #[test]
    fn alternate_state_buttons_are_not_drawn_together() {
        let r = one_bar("<Button Align='Left' Width='10' Height='30' CmdID='ID_ETC_NEXTONTOP' AutoVisible='1' /><Button Align='Left' Width='10' Height='30' CmdID='ID_ETC_NEXTONTOP' AutoVisible='2' /><Button Align='Left' Width='10' Height='30' CmdID='CMD_RESTORE_WINDOW' /><Button Align='Left' Width='10' Height='30' CmdID='CMD_ATTACH_WINDOW_CLOSE' /><Button Align='Left' Width='10' Height='30' CmdID='ID_APP_EXIT' />");
        assert_eq!(
            r.hit_test(5, 71),
            Some(SkinHit::Command("ID_APP_EXIT".into()))
        );
    }

    #[test]
    fn seek_bar_has_no_extra_accent_line() {
        let mut r =
            one_bar("<Slider Align='Left' Width='80' Height='30' CmdID='CMD_TIMEBAR_CTRL' />");
        let state = SkinState {
            position: 0.5,
            ..SkinState::default()
        };
        assert!(!r.render_with_state(None, &state).contains(&0x004f_a3ff));
    }

    #[test]
    fn fullscreen_glyph_has_outward_corners() {
        let (w, h) = (20usize, 20usize);
        let mut c = vec![0u32; w * h];
        draw_fullscreen_glyph(&mut c, w, h, Rect { x: 3, y: 3, w: 14, h: 13 }, 0xffffff);
        let on = |x: usize, y: usize| c[y * w + x] != 0;
        // Glyph is centered at media-icon size: box 6..14 x 5..13.
        assert!(on(6, 12) && on(6, 10) && on(8, 12));
        assert!(!on(8, 10), "bottom corners must not be hooked like top ones");
        assert!(on(6, 5) && on(8, 5) && on(6, 7) && !on(8, 7));
        assert!(!on(10, 9));
    }

    #[test]
    fn media_glyphs_have_expected_shapes() {
        let (w, h) = (60usize, 60usize);
        let r = Rect { x: 10, y: 10, w: 41, h: 40 };
        let px = |kind: &str| {
            let mut c = vec![0u32; w * h];
            draw_media_glyph(&mut c, w, h, r, kind, 0xffffff);
            c
        };
        let (play, pause, stop) = (px("play"), px("pause"), px("stop"));
        let on = |c: &Vec<u32>, x: usize, y: usize| c[y * w + x] != 0;
        assert!(on(&stop, 30, 30) && on(&stop, 26, 26) && on(&stop, 34, 34));
        assert!(!on(&stop, 12, 12));
        assert!(on(&pause, 25, 30) && on(&pause, 35, 30) && !on(&pause, 30, 30));
        let row = |y: usize| (0..w).filter(|x| on(&play, *x, y)).count();
        assert!(row(30) > row(23) + 4 && row(30) > row(37) + 4);
        assert!(row(30) > 8);
    }

    #[test]
    fn alignment_five_centres_vertically() {
        let r = one_bar("<Button Align='Left' Width='10' Height='10' Alignment='5' CmdID='X' />");
        assert_eq!(r.hit_test(2, 71), None);
        assert_eq!(r.hit_test(2, 85), Some(SkinHit::Command("X".into())));
    }

    #[test]
    fn message_labels_are_not_clickable_or_hoverable() {
        // CMD_TITLE_MESSAGE-style label spanning the bar: no hit, so the
        // title bar can drag the window and gets no hover wash. A real
        // button next to it still hits.
        let mut r = one_bar("<Label Align='Client' CmdID='CMD_TITLE_MESSAGE' FontSize='13' /><Button Align='Left' Width='10' Height='30' CmdID='ID_APP_EXIT' />");
        assert_eq!(r.hit_test(50, 85), None);
        assert_eq!(
            r.hit_test(5, 85),
            Some(SkinHit::Command("ID_APP_EXIT".into()))
        );
        r.set_hover(Some((50, 85)));
        let frame = r.render_with_state(None, &SkinState::default());
        // Hover over the label must not lighten the bar (base sprite 20,20,20).
        assert_eq!(frame[85 * 100 + 50], 0x0014_1414);
    }

    #[test]
    fn loading_logo_is_hidden() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Static Align='Client' State='CMD_LOADING_LOGO' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='10'>
                <Image Image='Main.png' Width='10' Height='10' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='10' />
            </Static>
        </Control></MainSkinArea></Skin>"#;
        let layout = SkinLayout::parse(xml).unwrap();
        let logo = layout
            .widgets
            .iter()
            .find(|w| !w.children.is_empty())
            .expect("loading logo widget");
        assert!(logo.hidden);
    }

    #[test]
    fn layout_spacers_do_not_paint() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Layout Align='Top' Width='10' Height='10' />
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' />
        </Control></MainSkinArea></Skin>"#;
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        let mut r = SkinRenderer::new(pkg, SkinLayout::parse(xml).unwrap(), 100, 100);
        let frame = r.render_with_state(None, &SkinState::default());
        assert!(frame[..10 * 100].iter().all(|p| *p == 0));
    }

    #[test]
    fn seek_fill_is_clipped_to_played_fraction() {
        let mut atlas = image::RgbaImage::from_pixel(100, 40, image::Rgba([20, 20, 20, 255]));
        for y in 0..10 {
            for x in 0..100 {
                atlas.put_pixel(x, y, image::Rgba([250, 225, 0, 255]));
            }
        }
        for y in 20..30 {
            for x in 0..100 {
                atlas.put_pixel(x, y, image::Rgba([128, 128, 128, 255]));
            }
        }
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Static Align='Bottom' Width='100' Height='30' ImageLeft='0' ImageTop='10' ImageWidth='100' ImageHeight='10'>
              <Slider Align='Client' CmdID='CMD_TIMEBAR_CTRL' ImageLeft='0' ImageTop='0' ImageWidth='100' ImageHeight='10' BackImageLeft='0' BackImageTop='20' BackImageWidth='100' BackImageHeight='10' ThumbWidth='0' ThumbHeight='0' />
            </Static>
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' />
        </Control></MainSkinArea></Skin>"#;
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_png(atlas))).unwrap();
        let mut r = SkinRenderer::new(pkg, SkinLayout::parse(xml).unwrap(), 100, 100);
        let state = SkinState {
            position: 0.5,
            ..SkinState::default()
        };
        let frame = r.render_with_state(None, &state);
        assert_eq!(frame[85 * 100 + 25], 0x00fa_e100);
        assert_eq!(frame[85 * 100 + 75], 0x0080_8080);
    }

    #[test]
    fn short_dock_button_is_vertically_centred() {
        let r = one_bar("<Button Align='Right' Width='10' Height='10' CmdID='X' />");
        assert_eq!(r.hit_test(95, 71), None);
        assert_eq!(r.hit_test(95, 85), Some(SkinHit::Command("X".into())));
    }

    #[test]
    fn bar_art_paints_full_width_and_children_sit_tight_to_edges() {
        let xml = r#"<Skin><MainSkinArea Image='Main.png'><Control>
            <Static Align='Top' Height='20' LeftMargin='10' RightMargin='10' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='20' />
            <Static Align='Bottom' Height='30' LeftMargin='10' RightMargin='10' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='20'>
                <Button Align='Right' Width='10' Height='30' CmdID='X' />
            </Static>
            <Static Align='Client' Contain='CMD_VIDEO_WINDOW' />
        </Control></MainSkinArea></Skin>"#;
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        let mut r = SkinRenderer::new(pkg, SkinLayout::parse(xml).unwrap(), 100, 100);
        let frame = r.render_with_state(None, &SkinState::default());
        assert_eq!(frame[2 * 100 + 2], 0x0014_1414);
        assert_eq!(frame[95 * 100 + 2], 0x0014_1414);
        assert_eq!(frame[95 * 100 + 97], 0x0014_1414);
        assert_eq!(r.hit_test(5, 85), None);
        // Right-docked child hugs the window edge (x 90..100), not the
        // bar's 10px art inset.
        assert_eq!(r.hit_test(85, 85), None);
        assert_eq!(r.hit_test(95, 85), Some(SkinHit::Command("X".into())));
    }

    #[test]
    fn close_button_hover_uses_yellow_atlas_state() {
        // Stock atlas: normal cell grey, hover cell (src.x + src.w) yellow.
        let mut atlas = image::RgbaImage::from_pixel(60, 30, image::Rgba([20, 20, 20, 255]));
        for y in 0..13 {
            for x in 0..14 {
                atlas.put_pixel(x, y, image::Rgba([160, 160, 160, 255]));
                atlas.put_pixel(x + 14, y, image::Rgba([255, 225, 0, 255]));
            }
        }
        let xml = "<Skin><MainSkinArea Image='Main.png'><Control><Static Align='Bottom' Height='30' Width='100' ImageLeft='0' ImageTop='0' ImageWidth='10' ImageHeight='30'><Button Align='Left' Width='14' Height='13' CmdID='ID_APP_EXIT' ImageLeft='0' ImageTop='0' ImageWidth='14' ImageHeight='13' /></Static><Static Align='Client' Contain='CMD_VIDEO_WINDOW' /></Control></MainSkinArea></Skin>";
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_png(atlas))).unwrap();
        let mut r = SkinRenderer::new(pkg, SkinLayout::parse(xml).unwrap(), 100, 100);
        // Short dock button is vertically centred in the 30px bar: y=78..91.
        let frame = r.render_with_state(None, &SkinState::default());
        assert_eq!(frame[82 * 100 + 5], 0x00a0_a0a0, "normal state is grey");
        r.set_hover(Some((5, 82)));
        let frame = r.render_with_state(None, &SkinState::default());
        assert_eq!(
            frame[82 * 100 + 5],
            0x00ff_e100,
            "hovered close glyph must use the yellow atlas state"
        );
    }

    #[test]
    fn removed_bottom_right_buttons_are_not_hit() {
        let r = one_bar("<Button Align='Right' Width='23' Height='22' CmdID='CMD_ATTACH_WINDOW_OPEN' /><Layout Align='Right' Width='8' /><Button Align='Right' Width='23' Height='22' CmdID='ID_CONTROL_BOX_WINDOW' /><Button Align='Right' Width='23' Height='22' CmdID='CMD_POPUPMENU_VIDEO_360VR' />");
        // Only the list (attach) button remains, at the far right.
        assert_eq!(
            r.hit_test(95, 85),
            Some(SkinHit::Command("CMD_ATTACH_WINDOW_OPEN".into()))
        );
        assert_eq!(r.hit_test(60, 85), None);
    }

    #[test]
    fn bottom_bar_fixed_height_at_any_scale() {
        let xml = "<Skin><MainSkinArea Image='Main.png'><Control><Static Align='Bottom' Height='40' Width='100'><Button Align='Left' Width='41' Height='40' CmdID='CMD_MEDIA_PLAY' /></Static><Static Align='Bottom' Height='25' Width='100' /><Static Align='Client' Contain='CMD_VIDEO_WINDOW' /></Control></MainSkinArea></Skin>";
        let pkg = SkinPackage::from_reader(std::io::Cursor::new(zip_bytes())).unwrap();
        let mut r = SkinRenderer::new(pkg, SkinLayout::parse(xml).unwrap(), 1667, 938);
        r.set_scale(2.0);
        // Seek 22 + transport 34 = 56 fixed, even at 200% DPI.
        assert_eq!(r.video_rect().h, 938 - 56);
        assert_eq!(r.play_rect.map(|b| (b.y, b.w, b.h)), Some((938 - 34, 41, 34)));
    }
}
