//! Finding, backing up and opening the Anki collection.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anki::collection::CollectionBuilder;
use anki::deckconfig::UpdateDeckConfigsRequest;
use anki::error::DbErrorKind;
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
}

/// The Anki base folder, as Anki desktop uses it:
/// Linux ~/.local/share/Anki2, macOS ~/Library/Application Support/Anki2,
/// Windows %APPDATA%\Anki2.
pub fn anki_base() -> Result<PathBuf> {
    if let Some(base) = std::env::var_os("ANKI_BASE") {
        return Ok(PathBuf::from(base));
    }
    let data = dirs::data_dir().context("cannot find the user data folder")?;
    Ok(data.join("Anki2"))
}

pub fn default_collection_path(profile: &str) -> Result<PathBuf> {
    let base = anki_base()?;
    let path = base.join(profile).join("collection.anki2");
    if path.exists() {
        return Ok(path);
    }
    let profiles: Vec<String> = fs::read_dir(&base)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().join("collection.anki2").exists())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if profiles.is_empty() {
        bail!(
            "no Anki collection found at {}.\nPass --collection <path to collection.anki2>.",
            path.display()
        );
    }
    bail!(
        "no profile \"{profile}\" in {}.\nFound profiles: {}\nPass --profile <name>.",
        base.display(),
        profiles.join(", ")
    )
}

/// Opens the collection. Anki keeps an exclusive lock on the database while
/// it runs, and so does rslib here, so both can never write at once: if Anki
/// desktop is open, opening fails and nothing is touched.
pub fn open(path: &Path, try_copy: bool) -> Result<Opened> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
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
        });
    }

    let col = build(path)?;
    // We hold the lock now, so the file cannot change under the copy.
    let backup = backup(path).context("backing up the collection")?;
    Ok(Opened {
        col,
        note: format!("{} · backup: {}", path.display(), backup.display()),
        temp_dir: None,
    })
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
    let dir = dirs::data_local_dir()
        .context("cannot find the local data folder")?
        .join("kana-anki")
        .join("backups");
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
    for (front, back) in words {
        let mut note = basic.new_note();
        note.set_field(0, front)?;
        note.set_field(1, back)?;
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
