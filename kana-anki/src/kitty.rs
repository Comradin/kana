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

/// What the terminal said about itself.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Probe {
    /// It answered the Kitty graphics query with OK.
    pub kitty: bool,
    /// Its background colour, if it told us (OSC 11).
    pub background: Option<[u8; 3]>,
}

/// Picks Kitty graphics when the terminal supports them (it answered the
/// graphics query, or announces itself as Kitty, Ghostty or WezTerm);
/// plain text otherwise.
pub fn resolve(mode: GraphicsMode, probe: Probe) -> GraphicsMode {
    match mode {
        GraphicsMode::Auto => {
            if probe.kitty || detect(|k| std::env::var(k).ok()) {
                GraphicsMode::Kitty
            } else {
                GraphicsMode::Text
            }
        }
        m => m,
    }
}

/// Asks the terminal whether it supports Kitty graphics and what its
/// background colour is. Works over ssh too, as it asks the terminal itself
/// rather than looking at environment variables. A primary device
/// attributes request goes last: every terminal answers it, so we know when
/// to stop waiting. Unix only; elsewhere nothing is asked.
pub fn probe() -> Probe {
    #[cfg(unix)]
    {
        if crossterm::terminal::enable_raw_mode().is_err() {
            return Probe::default();
        }
        let reply = unix_query(
            b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b]11;?\x1b\\\x1b[c",
            std::time::Duration::from_millis(500),
        );
        let _ = crossterm::terminal::disable_raw_mode();
        parse_probe(&reply)
    }
    #[cfg(not(unix))]
    {
        Probe::default()
    }
}

/// Asks the terminal for its background colour again (themes can switch
/// while kana-anki runs, e.g. light by day and dark at night). The terminal
/// must already be in raw mode. Unix only.
pub fn background() -> Option<[u8; 3]> {
    #[cfg(unix)]
    {
        let reply = unix_query(
            b"\x1b]11;?\x1b\\\x1b[c",
            std::time::Duration::from_millis(300),
        );
        parse_probe(&reply).background
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Writes `question` and reads the terminal's answer straight from the
/// file descriptor (not through std's buffered stdin, which could swallow
/// keys meant for crossterm) until the device attributes reply arrives.
#[cfg(unix)]
fn unix_query(question: &[u8], timeout: std::time::Duration) -> Vec<u8> {
    use std::os::fd::AsRawFd;
    let mut out = std::io::stdout();
    if out.write_all(question).and_then(|_| out.flush()).is_err() {
        return vec![];
    }
    let fd = std::io::stdin().as_raw_fd();
    let end = std::time::Instant::now() + timeout;
    let mut reply = Vec::new();
    while !da1_seen(&reply) {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        let n = unsafe { libc::poll(&mut pfd, 1, left.as_millis().max(1) as libc::c_int) };
        if n <= 0 {
            break;
        }
        let mut buf = [0u8; 256];
        // SAFETY: buf is valid for buf.len() bytes.
        let k = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if k <= 0 {
            break;
        }
        reply.extend_from_slice(&buf[..k as usize]);
    }
    reply
}

/// The answer to "ESC [ c" is "ESC [ ? … c".
#[cfg_attr(not(unix), allow(dead_code))]
fn da1_seen(reply: &[u8]) -> bool {
    let s = String::from_utf8_lossy(reply);
    s.find("\x1b[?").is_some_and(|i| s[i + 3..].contains('c'))
}

#[cfg_attr(not(unix), allow(dead_code))]
fn parse_probe(reply: &[u8]) -> Probe {
    let s = String::from_utf8_lossy(reply);
    let kitty = s.contains("_Gi=31;OK");
    let background = s.find("]11;rgb:").and_then(|i| {
        let rest = &s[i + 8..];
        let end = rest.find(['\x1b', '\x07']).unwrap_or(rest.len());
        let parts: Vec<u8> = rest[..end]
            .split('/')
            .filter_map(|h| {
                let h = &h[..h.len().min(2)];
                u8::from_str_radix(h, 16).ok()
            })
            .collect();
        (parts.len() == 3).then(|| [parts[0], parts[1], parts[2]])
    });
    Probe { kitty, background }
}

/// A text colour that stands out on `background`: light grey on dark
/// themes, near-black on light ones.
pub fn text_color_for(background: Option<[u8; 3]>) -> [u8; 3] {
    match background {
        Some([r, g, b]) if 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32 > 128.0 => {
            [0x20, 0x20, 0x20]
        }
        _ => [0xe6, 0xe6, 0xe6],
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
    fn parses_terminal_replies() {
        let ghostty = b"\x1b_Gi=31;OK\x1b\\\x1b]11;rgb:fafa/f9f9/f5f5\x1b\\\x1b[?62;22;52c";
        let p = parse_probe(ghostty);
        assert!(p.kitty);
        assert_eq!(p.background, Some([0xfa, 0xf9, 0xf5]));
        assert!(da1_seen(ghostty));
        assert_eq!(text_color_for(p.background), [0x20, 0x20, 0x20]);

        let plain = b"\x1b]11;rgb:1e/1e/1e\x07\x1b[?1;2c";
        let p = parse_probe(plain);
        assert!(!p.kitty);
        assert_eq!(text_color_for(p.background), [0xe6, 0xe6, 0xe6]);
        assert!(!da1_seen(b"\x1b_Gi=31;OK\x1b\\"));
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
