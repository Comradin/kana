//! The Kitty graphics protocol (supported by Kitty, Ghostty, WezTerm, …).
//! https://sw.kovidgoyal.net/kitty/graphics-protocol/

use std::io::Write;

use base64::Engine;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::glyphs::Image;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum GraphicsMode {
    Auto,
    Kitty,
    Text,
}

/// Picks Kitty graphics when the terminal announces itself as one that
/// supports them; plain text otherwise.
pub fn resolve(mode: GraphicsMode) -> GraphicsMode {
    match mode {
        GraphicsMode::Auto => {
            if detect(|k| std::env::var(k).ok()) {
                GraphicsMode::Kitty
            } else {
                GraphicsMode::Text
            }
        }
        m => m,
    }
}

fn detect(env: impl Fn(&str) -> Option<String>) -> bool {
    // tmux and screen swallow the escapes unless configured for passthrough.
    if env("TMUX").is_some() || env("STY").is_some() {
        return false;
    }
    if env("KITTY_WINDOW_ID").is_some() || env("GHOSTTY_RESOURCES_DIR").is_some() {
        return true;
    }
    let term = env("TERM").unwrap_or_default().to_lowercase();
    let program = env("TERM_PROGRAM").unwrap_or_default().to_lowercase();
    term.contains("kitty")
        || term.contains("ghostty")
        || program == "ghostty"
        || program == "wezterm"
}

/// Escape sequence that deletes all images placed on the screen.
pub const DELETE_ALL: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// Escape sequence that transmits `img` and shows it at the cursor, scaled
/// to `cols` × `rows` cells. The cursor does not move (C=1) and the terminal
/// sends no reply (q=2), so nothing ends up in the key input.
pub fn place(img: &Image, cols: u16, rows: u16) -> String {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&img.rgba).expect("writing to memory");
    let data = base64::engine::general_purpose::STANDARD.encode(z.finish().expect("zlib"));

    let mut out = String::with_capacity(data.len() + 256);
    let chunks: Vec<&[u8]> = data.as_bytes().chunks(4096).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=32,o=z,s={},v={},c={cols},r={rows},C=1,q=2,m={more};",
                img.width, img.height
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        out.push_str("\x1b\\");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ghostty_and_kitty() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(a, _)| *a == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(detect(env(&[("TERM_PROGRAM", "ghostty")])));
        assert!(detect(env(&[("TERM", "xterm-ghostty")])));
        assert!(detect(env(&[("KITTY_WINDOW_ID", "1")])));
        assert!(!detect(env(&[("TERM", "xterm-256color")])));
        assert!(!detect(env(&[("TERM", "xterm-ghostty"), ("TMUX", "x")])));
    }

    #[test]
    fn chunks_large_images() {
        // Noise does not compress, so this needs several chunks.
        let mut seed = 1u32;
        let rgba = (0..64 * 64 * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        let img = Image {
            width: 64,
            height: 64,
            rgba,
        };
        let s = place(&img, 8, 4);
        assert!(s.starts_with("\x1b_Ga=T,f=32,o=z,s=64,v=64,c=8,r=4,C=1,q=2,m=1;"));
        assert!(s.ends_with("\x1b\\"));
        assert!(s.contains("\x1b_Gm=0;"));
        assert!(s.matches("\x1b_G").count() > 2);
    }
}
