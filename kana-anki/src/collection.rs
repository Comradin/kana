//! Finding, backing up and opening the Anki collection.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anki::collection::CollectionBuilder;
use anki::deckconfig::UpdateDeckConfigsRequest;
use anki::error::DbErrorKind;
use anki::import_export::package::{ImportAnkiPackageOptions, UpdateCondition};
use anki::prelude::{AnkiError, Collection, DeckConfig};
use anki_proto::deck_config::deck_configs_for_update::current_deck::Limits;
use anki_proto::deck_config::UpdateDeckConfigsMode;
use anyhow::{anyhow, bail, Context, Result};

/// How many automatic backups to keep.
const KEEP_BACKUPS: usize = 10;

pub struct Opened {
    pub col: Collection,
    /// A line shown in the deck list (where the data lives, backup, copy).
    pub note: String,
    /// Set when reviewing a throwaway copy; deleted on exit.
    pub temp_dir: Option<PathBuf>,
    /// Set when the collection was created just now (for --import).
    pub created: Option<PathBuf>,
    /// The media folder (sounds, images) next to the collection.
    pub media: PathBuf,
}

/// Anki base folders to look in, as Anki desktop uses them:
/// `$ANKI_BASE`, else Linux ~/.local/share/Anki2 (and the Flatpak's
/// ~/.var/app/net.ankiweb.Anki/data/Anki2), macOS
/// ~/Library/Application Support/Anki2, Windows %APPDATA%\Anki2.
pub fn anki_bases() -> Vec<PathBuf> {
    if let Some(base) = std::env::var_os("ANKI_BASE") {
        return vec![PathBuf::from(base)];
    }
    let mut bases = Vec::new();
    if let Some(data) = dirs::data_dir() {
        bases.push(data.join("Anki2"));
    }
    if cfg!(target_os = "linux") {
        if let Some(home) = dirs::home_dir() {
            bases.push(home.join(".var/app/net.ankiweb.Anki/data/Anki2"));
        }
    }
    bases
}

/// kana-anki's data folder: `$XDG_DATA_HOME/kana-anki`, else
/// `~/.local/share/kana-anki`, on Linux and macOS alike (macOS deliberately
/// not ~/Library, so both systems look the same); `%LOCALAPPDATA%\kana-anki`
/// on Windows.
pub fn data_dir() -> Result<PathBuf> {
    let base = if cfg!(windows) {
        dirs::data_local_dir().context("cannot find %LOCALAPPDATA%")?
    } else {
        match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
            // The XDG spec says to ignore relative paths.
            Some(p) if p.is_absolute() => p,
            _ => dirs::home_dir()
                .context("cannot find the home folder")?
                .join(".local")
                .join("share"),
        }
    };
    Ok(base.join("kana-anki"))
}

/// kana-anki's own collection, used when there is no Anki on this computer.
pub fn own_collection_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("collection.anki2"))
}

/// Profiles (folders with a collection.anki2) in an Anki base folder.
fn profiles_in(base: &Path) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(base)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().join("collection.anki2").exists())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

pub enum Choice {
    /// An Anki profile's collection.
    Anki(PathBuf),
    /// kana-anki's own collection (no Anki profile on this computer).
    Own(PathBuf),
}

/// Picks the collection when --collection is not given:
/// 1. the named profile (default "User 1") in one of the Anki folders;
/// 2. without --profile, the only profile there is, if there is one;
/// 3. without any Anki profile, kana-anki's own collection, if it exists or
///    `create` is set (importing a deck creates it).
pub fn default_collection(profile: Option<&str>, create: bool) -> Result<Choice> {
    let bases = anki_bases();
    let wanted = profile.unwrap_or("User 1");
    for base in &bases {
        let path = base.join(wanted).join("collection.anki2");
        if path.exists() {
            return Ok(Choice::Anki(path));
        }
    }
    let found: Vec<(PathBuf, String)> = bases
        .iter()
        .flat_map(|b| profiles_in(b).into_iter().map(move |p| (b.clone(), p)))
        .collect();
    if profile.is_none() && found.len() == 1 {
        let (base, name) = &found[0];
        return Ok(Choice::Anki(base.join(name).join("collection.anki2")));
    }
    if !found.is_empty() {
        let list: Vec<String> = found
            .iter()
            .map(|(b, p)| format!("  {p}  ({})", b.display()))
            .collect();
        bail!(
            "no Anki profile \"{wanted}\". Found:\n{}\nPass --profile <name>.",
            list.join("\n")
        );
    }
    let own = own_collection_path()?;
    if own.exists() || create {
        if let Some(dir) = own.parent() {
            fs::create_dir_all(dir)?;
        }
        return Ok(Choice::Own(own));
    }
    let looked: Vec<String> = bases.iter().map(|b| format!("  {}", b.display())).collect();
    bail!(
        "no Anki collection found. Looked in:\n{}\n\
         To start without Anki, import a deck; kana-anki then keeps its own collection at\n  {}\n\
         e.g.  kana-anki --import deck.apkg\n\
         Or pass --collection <path to collection.anki2>, or set ANKI_BASE.",
        looked.join("\n"),
        own.display()
    )
}

/// Opens the collection. Anki keeps an exclusive lock on the database while
/// it runs, and so does rslib here, so both can never write at once: if Anki
/// desktop is open, opening fails and nothing is touched.
pub fn open(path: &Path, try_copy: bool, create: bool) -> Result<Opened> {
    check_not_package(path, "--collection")?;
    if !path.exists() {
        if !create {
            bail!("{} does not exist", path.display());
        }
        if try_copy {
            bail!("--try-copy needs an existing collection");
        }
        // A new, empty collection to import a deck package into.
        let col = build(path)?;
        return Ok(Opened {
            col,
            note: format!("{} (new collection)", path.display()),
            temp_dir: None,
            created: Some(path.to_path_buf()),
            media: media_folder(path),
        });
    }
    if try_copy {
        let dir = std::env::temp_dir().join(format!("kana-anki-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let copy = dir.join("collection.anki2");
        copy_with_wal(path, &copy)?;
        let col = build(&copy).inspect_err(|_| {
            let _ = fs::remove_dir_all(&dir);
        })?;
        return Ok(Opened {
            col,
            note: format!(
                "Throwaway copy of {} – answers are not saved.",
                path.display()
            ),
            temp_dir: Some(dir),
            created: None,
            media: media_folder(path),
        });
    }

    let col = build(path)?;
    // We hold the lock now, so the file cannot change under the copy.
    let backup = backup(path).context("backing up the collection")?;
    Ok(Opened {
        col,
        note: format!("{} · backup: {}", path.display(), backup.display()),
        temp_dir: None,
        created: None,
        media: media_folder(path),
    })
}

/// Anki keeps media next to the collection: collection.anki2 → collection.media.
fn media_folder(collection: &Path) -> PathBuf {
    collection.with_extension("media")
}

/// Deck packages (.apkg) and collection backups (.colpkg) are zip files,
/// not collections; say what to do instead of a database error.
fn check_not_package(path: &Path, flag: &str) -> Result<()> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "apkg" if flag == "--collection" => bail!(
            "{} is a deck package (.apkg), not a collection.\n\
             Import it into your collection with:\n  kana-anki --import \"{}\"\n\
             (add --collection <new file>.anki2 to put it into a collection of its own)",
            path.display(),
            path.display()
        ),
        "colpkg" => bail!(
            "{} is a collection backup (.colpkg). Restore it in Anki desktop \
             (File > Import), then open that collection.",
            path.display()
        ),
        _ => Ok(()),
    }
}

/// Imports a shared deck (.apkg) the way Anki's import dialog does by
/// default: new notes are added, notes already in the collection are updated
/// if the package has a newer version, and your own deck presets and review
/// history are kept. Returns a one-line summary.
pub fn import_apkg(col: &mut Collection, apkg: &Path) -> Result<String> {
    check_not_package(apkg, "--import")?;
    if !apkg.exists() {
        bail!("{} does not exist", apkg.display());
    }
    let is_apkg = apkg
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("apkg"));
    if !is_apkg {
        bail!("{} is not a deck package (.apkg)", apkg.display());
    }
    let log = col
        .import_apkg(
            apkg,
            ImportAnkiPackageOptions {
                merge_notetypes: false,
                update_notes: UpdateCondition::IfNewer as i32,
                update_notetypes: UpdateCondition::IfNewer as i32,
                with_scheduling: false,
                with_deck_configs: false,
            },
        )
        .map_err(|e| anyhow!("importing {}: {e:?}", apkg.display()))?
        .output;
    let name = apkg.file_name().unwrap_or_default().to_string_lossy();
    Ok(format!(
        "Imported {name}: {} new, {} updated, {} already there.",
        log.new.len(),
        log.updated.len(),
        log.duplicate.len() + log.first_field_match.len()
    ))
}

fn build(path: &Path) -> Result<Collection> {
    CollectionBuilder::new(path)
        .with_desktop_media_paths()
        .build()
        .map_err(|e| match &e {
            AnkiError::DbError { source } if source.kind == DbErrorKind::Locked => anyhow!(
                "the collection is in use (is Anki desktop open?). Close Anki, \
                 or use --try-copy to review a throwaway copy."
            ),
            AnkiError::DbError { source } if source.kind == DbErrorKind::FileTooNew => anyhow!(
                "the collection was written by a newer Anki than kana-anki knows. \
                 Update kana-anki (its Anki core version is set in Cargo.toml)."
            ),
            _ => anyhow!("opening {}: {e:?}", path.display()),
        })
}

fn copy_with_wal(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    let wal = wal_path(from);
    if wal.exists() {
        fs::copy(&wal, wal_path(to))?;
    }
    Ok(())
}

fn wal_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push("-wal");
    PathBuf::from(s)
}

/// Copies the collection to kana-anki's own backup folder and keeps the
/// newest KEEP_BACKUPS copies. Anki's own backups are not touched.
fn backup(path: &Path) -> Result<PathBuf> {
    let dir = data_dir()?.join("backups");
    fs::create_dir_all(&dir)?;
    let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let target = dir.join(format!("collection-{secs}.anki2"));
    copy_with_wal(path, &target)?;

    let mut olds: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|x| x == "anki2")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("collection-"))
        })
        .collect();
    olds.sort();
    while olds.len() > KEEP_BACKUPS {
        let old = olds.remove(0);
        let _ = fs::remove_file(wal_path(&old));
        let _ = fs::remove_file(old);
    }
    Ok(target)
}

/// Writes a small Japanese demo collection with FSRS on and the steps
/// 1m 10m (learning), 5m 10m (relearning) and a 4 day easy interval.
pub fn make_demo(path: &Path) -> Result<()> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let mut col = CollectionBuilder::new(path).build()?;
    let deck = col.get_or_create_normal_deck("Japanisch::Vokabeln")?;
    let basic = col
        .get_notetype_by_name("Basic")?
        .context("no Basic note type")?;
    let words = [
        ("日本語", "にほんご – Japanisch"),
        ("先生", "せんせい – Lehrer"),
        ("学生", "がくせい – Student"),
        ("ありがとう", "danke"),
        ("水", "みず – Wasser"),
        ("食べる", "たべる – essen"),
        ("コーヒー", "Kaffee"),
        ("<b>猫</b>", "ねこ – Katze"),
        ("駅<br>（えき）", "Bahnhof"),
        (
            "今日はいい天気ですね。",
            "Heute ist schönes Wetter, nicht wahr?",
        ),
    ];
    for (i, (front, back)) in words.into_iter().enumerate() {
        let mut note = basic.new_note();
        note.set_field(0, front)?;
        note.set_field(1, back)?;
        // Lesson tags, for trying --split-lessons.
        let lesson = match i {
            0..=3 => "L01",
            4..=6 => "L02",
            _ => "L03",
        };
        note.tags = vec![lesson.to_string()];
        col.add_note(&mut note, deck.id)?;
    }
    let furigana = col
        .get_notetype_by_name("Basic (and reversed card)")?
        .context("no reversed note type")?;
    let mut note = furigana.new_note();
    note.set_field(0, "Katze")?;
    note.set_field(1, "猫")?;
    col.add_note(&mut note, deck.id)?;

    let current = col.get_deck_configs_for_update(deck.id)?;
    let mut configs: Vec<DeckConfig> = current
        .all_config
        .into_iter()
        .filter_map(|c| c.config.map(Into::into))
        .collect();
    let conf = configs.first_mut().context("no deck preset")?;
    conf.inner.learn_steps = vec![1.0, 10.0];
    conf.inner.relearn_steps = vec![5.0, 10.0];
    conf.inner.graduating_interval_easy = 4;
    col.update_deck_configs(UpdateDeckConfigsRequest {
        target_deck_id: deck.id,
        configs,
        removed_config_ids: vec![],
        mode: UpdateDeckConfigsMode::Normal,
        card_state_customizer: String::new(),
        limits: Limits::default(),
        new_cards_ignore_review_limit: false,
        apply_all_parent_limits: false,
        fsrs: true,
        fsrs_reschedule: false,
        fsrs_health_check: false,
    })?;
    col.close(None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use anki::import_export::package::ExportAnkiPackageOptions;
    use anki::search::SearchNode;

    use super::*;

    /// The only test that changes environment variables.
    #[test]
    #[cfg(target_os = "linux")]
    fn picks_default_collection() {
        let dir = std::env::temp_dir().join(format!("kana-anki-env-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let base = dir.join("Anki2");
        fs::create_dir_all(&base).unwrap();
        std::env::set_var("ANKI_BASE", &base);
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));

        // No Anki profile and no own collection: explain, unless importing.
        let err = default_collection(None, false).err().unwrap().to_string();
        assert!(err.contains("--import"), "{err}");
        let Choice::Own(own) = default_collection(None, true).unwrap() else {
            panic!("expected own collection");
        };
        assert_eq!(own, dir.join("data/kana-anki/collection.anki2"));

        // A single profile with another name is used without --profile.
        fs::create_dir_all(base.join("Marcus")).unwrap();
        fs::write(base.join("Marcus/collection.anki2"), b"").unwrap();
        let Choice::Anki(p) = default_collection(None, false).unwrap() else {
            panic!("expected Anki profile");
        };
        assert!(p.ends_with("Marcus/collection.anki2"));
        // A wrong --profile lists what is there.
        let err = default_collection(Some("Nope"), true)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("Marcus"), "{err}");

        std::env::remove_var("ANKI_BASE");
        std::env::remove_var("XDG_DATA_HOME");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imports_apkg_into_new_collection() {
        let dir = std::env::temp_dir().join(format!("kana-anki-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let demo = dir.join("demo.anki2");
        make_demo(&demo).unwrap();

        // Export the demo deck the way AnkiWeb shares decks: no scheduling.
        let apkg = dir.join("Japanisch.apkg");
        let mut col = build(&demo).unwrap();
        col.export_apkg(
            &apkg,
            ExportAnkiPackageOptions {
                with_scheduling: false,
                with_deck_configs: false,
                with_media: false,
                legacy: false,
            },
            SearchNode::WholeCollection,
            None,
        )
        .unwrap();
        col.close(None).unwrap();

        let err = open(&apkg, false, false).err().unwrap().to_string();
        assert!(err.contains("--import"), "{err}");

        let target = dir.join("new.anki2");
        let mut opened = open(&target, false, true).unwrap();
        let summary = import_apkg(&mut opened.col, &apkg).unwrap();
        assert!(summary.contains("11 new"), "{summary}");
        // Importing again adds nothing.
        let again = import_apkg(&mut opened.col, &apkg).unwrap();
        assert!(again.contains("0 new"), "{again}");
        let deck = opened.col.get_deck_id("Japanisch::Vokabeln").unwrap();
        assert!(deck.is_some());
        opened.col.close(None).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
