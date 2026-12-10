//! kana-anki: review Anki decks in the terminal.
//!
//! The collection is opened with Anki's own Rust core (rslib), so scheduling
//! (SM-2 or FSRS, learning and relearning steps, limits, burying) follows the
//! deck presets exactly as Anki desktop would, and reviews sync normally.

mod card_text;
mod collection;
mod glyphs;
mod kitty;
mod ui;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Path to a collection.anki2 file. Defaults to the Anki profile's
    /// collection (see --profile).
    #[arg(long, short)]
    collection: Option<PathBuf>,

    /// Anki profile name, used when --collection is not given. Defaults to
    /// "User 1", or the only profile there is.
    #[arg(long, short)]
    profile: Option<String>,

    /// Review a throwaway copy of the collection instead of the real one.
    /// Nothing you answer is saved. Good for a first try.
    #[arg(long)]
    try_copy: bool,

    /// How to show large Japanese text: auto, kitty or text.
    #[arg(long, default_value = "auto")]
    graphics: kitty::GraphicsMode,

    /// Font file (TTF/OTF) for the large Japanese text. Defaults to the
    /// bundled Noto Sans JP.
    #[arg(long)]
    font: Option<PathBuf>,

    /// Colour of the large Japanese text as hex RGB, e.g. e6e6e6.
    #[arg(long, default_value = "e6e6e6")]
    text_color: String,

    /// Import a shared deck (.apkg, e.g. from ankiweb.net/shared/decks) into
    /// the collection first, like Anki's File > Import. If --collection
    /// names a file that does not exist yet, a new collection is created.
    #[arg(long, value_name = "APKG")]
    import: Option<PathBuf>,

    /// Create a small demo collection at this path and exit (for testing).
    #[arg(long, value_name = "PATH")]
    make_demo: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();

    if let Some(path) = args.make_demo {
        collection::make_demo(&path)?;
        println!("Demo collection written to {}", path.display());
        return Ok(());
    }

    let mut own_note = None;
    let path = match args.collection {
        Some(p) => p,
        None => {
            match collection::default_collection(args.profile.as_deref(), args.import.is_some())? {
                collection::Choice::Anki(p) => p,
                collection::Choice::Own(p) => {
                    own_note = Some("kana-anki's own collection (no Anki profile found)");
                    p
                }
            }
        }
    };
    let color = glyphs::parse_hex_color(&args.text_color)?;
    let font = glyphs::load_font(args.font.as_deref())?;
    let graphics = kitty::resolve(args.graphics);

    let mut opened = collection::open(&path, args.try_copy, args.import.is_some())?;
    if let Some(n) = own_note {
        opened.note = format!("{n} · {}", opened.note);
    }
    if let Some(apkg) = &args.import {
        match collection::import_apkg(&mut opened.col, apkg) {
            Ok(summary) => opened.note = format!("{summary} · {}", opened.note),
            Err(e) => {
                let _ = opened.col.close(None);
                if let Some(dir) = opened.temp_dir {
                    let _ = std::fs::remove_dir_all(dir);
                }
                // Do not leave an empty collection behind.
                if let Some(new) = opened.created {
                    let _ = std::fs::remove_file(&new);
                    let _ = std::fs::remove_dir_all(new.with_extension("media"));
                }
                return Err(e);
            }
        }
    }
    let result = ui::run(
        opened.col,
        ui::Options {
            graphics,
            font,
            color,
            note: opened.note,
        },
    );
    // The collection is closed inside ui::run (or dropped on error); remove
    // a throwaway copy afterwards.
    if let Some(dir) = opened.temp_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}
