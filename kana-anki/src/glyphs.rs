//! Rendering a line of Japanese text into an RGBA image.

use std::path::Path;

use ab_glyph::{point, Font, FontArc, Glyph, PxScale, ScaleFont};
use anyhow::{bail, Context, Result};

/// Noto Sans JP (SIL OFL 1.1), shared with the desktop app.
static BUNDLED_FONT: &[u8] = include_bytes!("../../fyne/fonts/NotoSansJP-Regular.otf");

pub fn load_font(path: Option<&Path>) -> Result<FontArc> {
    match path {
        Some(p) => {
            let data = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
            FontArc::try_from_vec(data)
                .with_context(|| format!("{} is not a usable font", p.display()))
        }
        None => Ok(FontArc::try_from_slice(BUNDLED_FONT)?),
    }
}

pub fn parse_hex_color(s: &str) -> Result<[u8; 3]> {
    let s = s.trim_start_matches('#');
    if s.len() != 6 {
        bail!("colour must be six hex digits like e6e6e6");
    }
    let v = u32::from_str_radix(s, 16).context("colour must be hex like e6e6e6")?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA, row by row.
    pub rgba: Vec<u8>,
}

/// Width in pixels that `text` takes at `px` pixels font size.
pub fn text_width(font: &FontArc, text: &str, px: f32) -> f32 {
    let f = font.as_scaled(PxScale::from(px));
    let mut w = 0.0;
    let mut prev = None;
    for c in text.chars() {
        let id = f.glyph_id(c);
        if let Some(p) = prev {
            w += f.kern(p, id);
        }
        w += f.h_advance(id);
        prev = Some(id);
    }
    w
}

/// Share of the base size used for furigana.
pub const RUBY_SCALE: f32 = 0.45;

/// One piece of a line: base text with an optional reading above it.
pub type Segment = (String, Option<String>);

/// Width of a line of segments: each segment as wide as the wider of its
/// base text and its reading.
pub fn segments_width(font: &FontArc, segs: &[Segment], px: f32) -> f32 {
    segs.iter()
        .map(|(base, reading)| {
            let bw = text_width(font, base, px);
            let rw = reading
                .as_deref()
                .map_or(0.0, |r| text_width(font, r, px * RUBY_SCALE));
            bw.max(rw)
        })
        .sum()
}

/// Height of a line of segments in pixels at `px`, with room for readings
/// if any segment has one.
pub fn segments_height(segs: &[Segment], px: f32) -> f32 {
    if segs.iter().any(|s| s.1.is_some()) {
        px * (1.0 + RUBY_SCALE)
    } else {
        px
    }
}

/// Renders `text` on one line at `px` pixels per em, centred in an image of
/// `width` × `height` pixels. The background is transparent so the
/// terminal's own background shows through.
#[cfg(test)]
pub fn render_line(
    font: &FontArc,
    text: &str,
    px: f32,
    width: u32,
    height: u32,
    color: [u8; 3],
) -> Image {
    render_segments(font, &[(text.to_string(), None)], px, width, height, color)
}

/// Renders segments centred in a `width` × `height` image, readings in
/// smaller type above their base text (furigana).
pub fn render_segments(
    font: &FontArc,
    segs: &[Segment],
    px: f32,
    width: u32,
    height: u32,
    color: [u8; 3],
) -> Image {
    let mut img = Image {
        width,
        height,
        rgba: vec![0u8; (width * height * 4) as usize],
    };
    let base_f = font.as_scaled(PxScale::from(px));
    let rpx = px * RUBY_SCALE;
    let ruby_f = font.as_scaled(PxScale::from(rpx));
    let has_ruby = segs.iter().any(|s| s.1.is_some());
    let base_h = base_f.ascent() - base_f.descent();
    let ruby_h = if has_ruby {
        ruby_f.ascent() - ruby_f.descent()
    } else {
        0.0
    };
    // Centre the block (readings + base line) vertically.
    let top = (height as f32 - base_h - ruby_h) / 2.0;
    let ruby_baseline = top + ruby_f.ascent();
    let baseline = top + ruby_h + base_f.ascent();

    let mut x = ((width as f32 - segments_width(font, segs, px)) / 2.0).max(0.0);
    for (base, reading) in segs {
        let bw = text_width(font, base, px);
        let rw = reading.as_deref().map_or(0.0, |r| text_width(font, r, rpx));
        let w = bw.max(rw);
        draw_text(
            font,
            &mut img,
            base,
            px,
            x + (w - bw) / 2.0,
            baseline,
            color,
        );
        if let Some(r) = reading {
            draw_text(
                font,
                &mut img,
                r,
                rpx,
                x + (w - rw) / 2.0,
                ruby_baseline,
                color,
            );
        }
        x += w;
    }
    img
}

fn draw_text(
    font: &FontArc,
    img: &mut Image,
    text: &str,
    px: f32,
    mut x: f32,
    baseline: f32,
    color: [u8; 3],
) {
    let scale = PxScale::from(px);
    let f = font.as_scaled(scale);
    let (width, height) = (img.width, img.height);
    let mut prev = None;
    for c in text.chars() {
        let id = f.glyph_id(c);
        if let Some(p) = prev {
            x += f.kern(p, id);
        }
        let glyph: Glyph = id.with_scale_and_position(scale, point(x, baseline));
        x += f.h_advance(id);
        prev = Some(id);
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px_x = gx as i64 + b.min.x as i64;
                let px_y = gy as i64 + b.min.y as i64;
                if px_x < 0 || px_y < 0 || px_x >= width as i64 || px_y >= height as i64 {
                    return;
                }
                let i = ((px_y as u32 * width + px_x as u32) * 4) as usize;
                let a = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                if a > img.rgba[i + 3] {
                    img.rgba[i] = color[0];
                    img.rgba[i + 1] = color[1];
                    img.rgba[i + 2] = color[2];
                    img.rgba[i + 3] = a;
                }
            });
        }
    }
}

/// True if the font has a glyph for every non-space character.
pub fn covers(font: &FontArc, text: &str) -> bool {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .all(|c| font.glyph_id(c).0 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_kanji_with_ink() {
        let font = load_font(None).unwrap();
        assert!(covers(&font, "日本語ありがとうコーヒー"));
        // PxScale is the line height (ascent + descent), not the em size:
        // Noto Sans JP's line is about 1.45 em, so a 64 px line has 44 px
        // wide kanji.
        let w = text_width(&font, "日本語", 64.0);
        assert!((125.0..=140.0).contains(&w), "width {w}");
        let img = render_line(&font, "日本語", 64.0, 240, 80, [255, 255, 255]);
        assert_eq!((img.width, img.height), (240, 80));
        // Centred: the outer 20 pixels on each side stay empty.
        for y in 0..80 {
            for x in (0..20).chain(220..240) {
                assert_eq!(img.rgba[((y * 240 + x) * 4 + 3) as usize], 0);
            }
        }
        let ink = img.rgba.chunks(4).filter(|p| p[3] > 128).count();
        assert!(ink > 500, "ink {ink}");
    }

    #[test]
    fn hex_colour() {
        assert_eq!(parse_hex_color("#ff8000").unwrap(), [255, 128, 0]);
        assert!(parse_hex_color("fff").is_err());
    }
}
