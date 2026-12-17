//! kana-anki: review Anki decks in the terminal.
//!
//! The collection is opened with Anki's own Rust core (rslib), so scheduling
//! (SM-2 or FSRS, learning and relearning steps, limits, burying) follows the
//! deck presets exactly as Anki desktop would, and reviews sync normally.

mod audio;
mod card_text;
mod collection;
mod glyphs;
mod kitty;
mod lessons;
mod ui;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Path to a collection.anki2 file. Defaults to the Anki profile's
    /// collection (see --profile) if Anki is installed, else kana-anki's own
    /// in ~/.local/share/kana-anki (%LOCALAPPDATA%\kana-anki on Windows).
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

    /// Colour of the large Japanese text as hex RGB, e.g. e6e6e6. Default:
    /// light grey on dark terminal themes, near-black on light ones; checked again for every card, so a theme that switches (light by day, dark at night) is followed.
    #[arg(long)]
    text_color: Option<String>,

    /// Do not play the cards' sounds.
    #[arg(long)]
    no_audio: bool,

    /// Program that plays a sound file, with its options; {} stands for the
    /// file (else it goes last), e.g. "mpv --no-video". Default: the first
    /// of afplay (macOS), mpv, ffplay, pw-play, paplay found.
    #[arg(long, value_name = "CMD")]
    audio_player: Option<String>,

    /// Import a shared deck (.apkg, e.g. from ankiweb.net/shared/decks) into
    /// the collection first, like Anki's File > Import. If --collection
    /// names a file that does not exist yet, a new collection is created.
    #[arg(long, value_name = "APKG")]
    import: Option<PathBuf>,

    /// Split DECK into one sub-deck per lesson (DECK::L01, DECK::L02, …),
    /// using a lesson field or lesson tags of its notes. Shows the plan and
    /// exits; add --apply to do it.
    #[arg(long, value_name = "DECK")]
    split_lessons: Option<String>,

    /// Carry out --split-lessons.
    #[arg(long, requires = "split_lessons")]
    apply: bool,

    /// With --split-lessons: lessons up to this number start unlocked
    /// (default: only the first lesson).
    #[arg(long, value_name = "N", requires = "split_lessons")]
    unlocked: Option<u32>,

    /// Share of a lesson's cards that must be known before the next lesson
    /// unlocks, in percent.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u32).range(1..=100))]
    unlock_percent: u32,

    /// A card counts as known with an FSRS stability (or, without FSRS, an
    /// interval) of at least this many days.
    #[arg(long, default_value_t = 7)]
    known_days: u32,

    /// Delete DECK, its sub-decks and all their cards, after asking. A backup
    /// is taken first, as always.
    #[arg(long, value_name = "DECK")]
    delete_deck: Option<String>,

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

    let path = match args.collection {
        Some(p) => p,
        None => {
            match collection::default_collection(args.profile.as_deref(), args.import.is_some())? {
                collection::Choice::Anki(p) => p,
                collection::Choice::Own(p) => p,
            }
        }
    };
    let gate = lessons::Gate {
        share: args.unlock_percent as f32 / 100.0,
        days: args.known_days,
    };
    if let Some(deck) = &args.delete_deck {
        let mut opened = collection::open(&path, args.try_copy, false)?;
        let result = delete_deck(&mut opened.col, deck);
        let closed = opened.col.close(None);
        if let Some(dir) = opened.temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        return result.and(closed.map_err(Into::into));
    }
    if let Some(deck) = &args.split_lessons {
        let mut opened = collection::open(&path, args.try_copy, false)?;
        let result = split(&mut opened.col, deck, args.apply, args.unlocked);
        let closed = opened.col.close(None);
        if let Some(dir) = opened.temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        return result.and(closed.map_err(Into::into));
    }
    let probe = if args.graphics == kitty::GraphicsMode::Text {
        kitty::Probe::default()
    } else {
        kitty::probe()
    };
    let color = match &args.text_color {
        Some(c) => glyphs::parse_hex_color(c)?,
        None => kitty::text_color_for(probe.background),
    };
    let font = glyphs::load_font(args.font.as_deref())?;
    let graphics = kitty::resolve(args.graphics, probe);

    let mut opened = collection::open(&path, args.try_copy, args.import.is_some())?;
    if let Some(apkg) = &args.import {
        match collection::import_apkg(&mut opened.col, apkg) {
            Ok(summary) => opened.note = join_note(&summary, &opened.note),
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
    let player = if args.no_audio {
        None
    } else {
        match &args.audio_player {
            Some(c) => Some(
                audio::parse_player(c).ok_or_else(|| anyhow::anyhow!("--audio-player is empty"))?,
            ),
            None => audio::find_player(),
        }
        .map(|cmd| audio::Player::new(cmd, opened.media.clone()))
    };
    if player.is_none() && !args.no_audio {
        opened.note = join_note(&opened.note, "no sound player found (see --audio-player)");
    }
    let result = ui::run(
        opened.col,
        ui::Options {
            graphics,
            font,
            color,
            auto_color: args.text_color.is_none(),
            gate,
            note: opened.note,
            player,
            audio_wanted: !args.no_audio,
        },
    );
    // The collection is closed inside ui::run (or dropped on error); remove
    // a throwaway copy afterwards.
    if let Some(dir) = opened.temp_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

fn split(
    col: &mut anki::prelude::Collection,
    deck: &str,
    apply: bool,
    unlocked: Option<u32>,
) -> Result<()> {
    let plan = lessons::plan_split(col, deck)?;
    print!("{}", plan.report());
    if plan.lessons.is_empty() {
        anyhow::bail!("nothing to split");
    }
    if !apply {
        println!("Nothing changed yet. Run again with --apply to create these decks.");
        return Ok(());
    }
    lessons::apply_split(col, &plan, unlocked)?;
    let first = *plan.lessons.keys().next().unwrap();
    let open = unlocked.unwrap_or(first);
    println!(
        "Done. Lessons up to L{open:02} are open, the rest unlock as you learn. \
         New cards come lesson by lesson (preset gather order set to \"Deck\")."
    );
    Ok(())
}

fn delete_deck(col: &mut anki::prelude::Collection, deck: &str) -> Result<()> {
    let Some(id) = col.get_deck_id(deck)? else {
        let names: Vec<String> = col
            .get_all_normal_deck_names(false)?
            .into_iter()
            .map(|(_, n)| format!("  {n}"))
            .collect();
        anyhow::bail!("no deck named \"{deck}\". Decks:\n{}", names.join("\n"));
    };
    let search = lessons::deck_search(deck);
    let cards = col
        .search_cards(search.as_str(), anki::search::SortMode::NoOrder)?
        .len();
    println!("Delete \"{deck}\" with its sub-decks and {cards} cards? Type yes to confirm:");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim() != "yes" {
        println!("Nothing deleted.");
        return Ok(());
    }
    let removed = col.remove_decks_and_child_decks(&[id])?.output;
    println!("Deleted \"{deck}\" ({removed} cards).");
    Ok(())
}

/// Joins two status notes with " · ", leaving out empty ones.
fn join_note(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a} · {b}"),
    }
}
