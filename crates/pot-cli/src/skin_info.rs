//! `pot skin-info` — inspect and render PotMPV `.dsf` skin packages.
//!
//! This is the quickest way to check that a skin's layout/preprocessor is
//! understood: it prints the archive inventory, parses a layout, and can
//! render a sample frame (with the video cut-out filled by a test pattern)
//! to a PNG.

use std::path::{Path, PathBuf};

use pot_skin::{
    draw_text_shadow, fill_rect, SkinLayout, SkinPackage, SkinRenderer, SkinState, SkinVars,
};

use crate::probe_args::{parse_size, Args};

pub fn run(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    a.reject_unknown(&["layout", "extract", "render", "out", "quiet"])?;
    let Some(path) = a.positional().first() else {
        return Err(
            "usage: pot skin-info <file.dsf> [--layout VideoSkin.xml] [--extract DIR] [--render WxH --out frame.png]"
                .into(),
        );
    };
    let package = SkinPackage::open(path)?;
    println!("skin: {path}");
    println!("entries: {}", package.len());
    println!("images: {}", package.images().len());
    let layouts = package.layouts();
    println!("layouts: {}", layouts.len());
    for layout in &layouts {
        println!("  {layout}");
    }

    if let Some(dir) = a.value("extract") {
        let written = package.extract(Path::new(dir))?;
        println!("extracted {written} entries to {dir}");
    }

    let layout_name = a
        .value("layout")
        .map(str::to_string)
        .or_else(|| {
            layouts
                .iter()
                .find(|l| l.eq_ignore_ascii_case("VideoSkin.xml"))
                .map(|s| s.to_string())
        })
        .or_else(|| layouts.first().map(|s| s.to_string()))
        .ok_or_else(|| "skin has no XML layout".to_string())?;
    let vars = SkinVars::for_layout(&layout_name);
    let xml = package.expand(&layout_name, &vars)?;
    let layout = SkinLayout::parse(&xml)?;
    println!("layout: {layout_name}");
    println!(
        "  background: {}",
        layout.background.as_deref().unwrap_or("(none)")
    );
    println!("  video cut-out: {}", layout.has_video_rect());

    if let Some(size) = a.value("render") {
        let (w, h) = parse_size(size)?;
        let mut renderer = SkinRenderer::new(package, layout, w, h);
        let video_rect = renderer.video_rect();
        println!(
            "  render {}x{} video {}x{}+{},{}",
            w, h, video_rect.w, video_rect.h, video_rect.x, video_rect.y
        );
        let mut pattern = vec![0u32; (video_rect.w * video_rect.h) as usize];
        for y in 0..video_rect.h {
            for x in 0..video_rect.w {
                let r = (x * 255 / video_rect.w.max(1)) as u32;
                let g = (y * 255 / video_rect.h.max(1)) as u32;
                pattern[(y * video_rect.w + x) as usize] = (r << 16) | (g << 8) | 0x40;
            }
        }
        let mut frame = renderer.render_with_state(
            Some(&pattern),
            &SkinState {
                position: 0.35,
                volume: 0.7,
                muted: false,
                playing: true,
                buffered: vec![(0.0, 0.6)],
            },
        );
        draw_text_shadow(
            &mut frame,
            w as usize,
            h as usize,
            12,
            10,
            "PotMPV skin preview",
            2,
            0x00f0f0f0,
        );
        fill_rect(
            &mut frame,
            w as usize,
            h as usize,
            pot_skin::Rect {
                x: 12,
                y: 34,
                w: 120,
                h: 2,
            },
            0x00_4f_a3_ff,
        );
        let out = a
            .value("out")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("pot-skin-preview.png"));
        renderer.save_png(&frame, &out)?;
        println!("  wrote {}", out.display());
    }
    Ok(())
}
