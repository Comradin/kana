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

/// Renders `text` on one line at `px` pixels per em, centred in an image of
/// `width` × `height` pixels. The background is transparent so the
/// terminal's own background shows through.
pub fn render_line(
    font: &FontArc,
    text: &str,
    px: f32,
    width: u32,
    height: u32,
    color: [u8; 3],
) -> Image {
    let scale = PxScale::from(px);
    let f = font.as_scaled(scale);
    let mut rgba = vec![0u8; (width * height * 4) as usize];

    // Centre the line box (ascent + descent) vertically.
    let line_h = f.ascent() - f.descent();
    let top = (height as f32 - line_h) / 2.0;
    let baseline = top + f.ascent();

    let mut x = ((width as f32 - text_width(font, text, px)) / 2.0).max(0.0);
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
                if a > rgba[i + 3] {
                    rgba[i] = color[0];
                    rgba[i + 1] = color[1];
                    rgba[i + 2] = color[2];
                    rgba[i + 3] = a;
                }
            });
        }
    }
    Image {
        width,
        height,
        rgba,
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
