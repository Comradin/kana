//! Lessons as a queue of new cards.
//!
//! A textbook deck is split into one sub-deck per lesson, named `L01`, `L02`,
//! … under the original deck. Lessons not yet unlocked get a "this deck" new
//! card limit of 0, which Anki (desktop, AnkiDroid, here) honours, so no new
//! cards come from them. A lesson is unlocked once enough of the lesson
//! before it is known well (by default 80 % of its cards with an FSRS
//! stability of at least 7 days, or an interval of 7 days without FSRS).
//! Studying the parent deck then shows reviews of all unlocked lessons and
//! new cards lesson by lesson.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anki::deckconfig::{NewCardGatherPriority, UpdateDeckConfigsRequest};
use anki::decks::DeckKind;
use anki::prelude::{BoolKey, Collection, DeckConfig, DeckId, NoteId};
use anki::search::SortMode;
use anki::services::NotesService;
use anki_proto::deck_config::deck_configs_for_update::current_deck::Limits;
use anki_proto::deck_config::UpdateDeckConfigsMode;
use anyhow::{bail, Context, Result};
use regex::Regex;

/// When the next lesson opens.
#[derive(Clone, Copy, Debug)]
pub struct Gate {
    /// Share of a lesson's cards that must be known, 0..=1.
    pub share: f32,
    /// Stability (FSRS) or interval (SM-2) in days that counts as known.
    pub days: u32,
}

/// Lesson sub-deck names: L01, L1, Lektion 01, Lesson 4, Kapitel 3, 第4課 …
/// Other sub-decks (Zahlen, Zusatzvokabular) are not lessons and are left
/// alone.
static LESSON_DECK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:l|lektion|lesson|lection|kapitel|chapter|unit|第)[\s_\-\.]*0*(\d{1,3})(?:課)?$",
    )
    .unwrap()
});

/// Field names that hold a lesson number.
static LESSON_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)lesson|lektion|lection|lecture|chapter|kapitel|unit|課|^l$|^lec$|^ch$")
        .unwrap()
});

/// Tags that name a lesson: L04, lesson_4, Lektion-04, MNN::04, 第4課, ch4 …
static LESSON_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (?: ^ | :: | [_\-\s] )
        (?: l | lesson | lektion | lection | lec | chapter | kapitel | ch | unit | 第 )
        [_\-\s:\.]* 0*(\d{1,3}) (?: 課 )? $
      | ^ (?: .*:: )? 0*(\d{1,3}) $
      | ^ 0*(\d{1,3}) 課 $",
    )
    .unwrap()
});

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{1,3}").unwrap());

/// The lesson a note belongs to, from a lesson field or a tag.
pub fn lesson_of(fields: &[(&str, &str)], tags: &[String]) -> Option<(u32, String)> {
    for (name, value) in fields {
        if LESSON_FIELD.is_match(name) {
            if let Some(m) = NUMBER.find(&crate::card_text::html_to_lines(value).join(" ")) {
                if let Ok(n) = m.as_str().parse::<u32>() {
                    if n > 0 {
                        return Some((n, format!("field \"{name}\"")));
                    }
                }
            }
        }
    }
    for tag in tags {
        if let Some(c) = LESSON_TAG.captures(tag) {
            let n = c
                .iter()
                .skip(1)
                .flatten()
                .next()
                .and_then(|m| m.as_str().parse::<u32>().ok());
            if let Some(n) = n.filter(|n| *n > 0) {
                return Some((n, "tags".to_string()));
            }
        }
    }
    None
}

fn leaf(name: &str) -> &str {
    name.rsplit_once("::").map_or(name, |(_, l)| l)
}

pub fn lesson_deck_name(parent: &str, n: u32) -> String {
    format!("{parent}::L{n:02}")
}

/// Quotes a deck name for an Anki search.
pub fn deck_search(name: &str) -> String {
    let escaped: String = name
        .chars()
        .flat_map(|c| match c {
            '"' | '\\' | '*' | '_' => vec!['\\', c],
            c => vec![c],
        })
        .collect();
    format!("\"deck:{escaped}\"")
}

pub struct Plan {
    pub deck: String,
    pub deck_id: DeckId,
    pub lessons: BTreeMap<u32, Vec<NoteId>>,
    pub unknown: Vec<NoteId>,
    /// How lessons were found ("tags", "field \"Lesson\"").
    pub sources: Vec<String>,
    /// For the report when nothing was found.
    pub field_names: Vec<String>,
    pub sample_tags: Vec<String>,
}

/// Works out which note goes to which lesson, without changing anything.
pub fn plan_split(col: &mut Collection, deck: &str) -> Result<Plan> {
    let deck_id = col
        .get_deck_id(deck)?
        .with_context(|| format!("no deck named \"{deck}\""))?;
    let deck = col
        .get_deck(deck_id)?
        .context("deck vanished")?
        .human_name();
    let nids = col.search_notes_unordered(deck_search(&deck).as_str())?;
    let mut plan = Plan {
        deck,
        deck_id,
        lessons: BTreeMap::new(),
        unknown: vec![],
        sources: vec![],
        field_names: vec![],
        sample_tags: vec![],
    };
    let mut names_by_type = BTreeMap::new();
    for nid in nids {
        let note = col.get_note(anki_proto::notes::NoteId { nid: nid.0 })?;
        let names: &Vec<String> = match names_by_type.entry(note.notetype_id) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let nt = col
                    .get_notetype(anki::prelude::NotetypeId(note.notetype_id))?
                    .context("missing note type")?;
                e.insert(nt.fields.iter().map(|f| f.name.clone()).collect())
            }
        };
        for n in names {
            if !plan.field_names.contains(n) {
                plan.field_names.push(n.clone());
            }
        }
        for t in &note.tags {
            if plan.sample_tags.len() < 15 && !plan.sample_tags.contains(t) {
                plan.sample_tags.push(t.clone());
            }
        }
        let fields: Vec<(&str, &str)> = names
            .iter()
            .map(String::as_str)
            .zip(note.fields.iter().map(String::as_str))
            .collect();
        match lesson_of(&fields, &note.tags) {
            Some((n, source)) => {
                plan.lessons.entry(n).or_default().push(nid);
                if !plan.sources.contains(&source) {
                    plan.sources.push(source);
                }
            }
            None => plan.unknown.push(nid),
        }
    }
    Ok(plan)
}

impl Plan {
    pub fn report(&self) -> String {
        let mut out = format!("Deck \"{}\":\n", self.deck);
        if self.lessons.is_empty() {
            out.push_str("No lesson numbers found in fields or tags.\n");
            out.push_str(&format!("Fields: {}\n", self.field_names.join(", ")));
            out.push_str(&format!("Some tags: {}\n", self.sample_tags.join(", ")));
            return out;
        }
        out.push_str(&format!("Lessons from {}:\n", self.sources.join(" and ")));
        for (n, nids) in &self.lessons {
            out.push_str(&format!(
                "  {}  {} notes\n",
                lesson_deck_name(&self.deck, *n),
                nids.len()
            ));
        }
        if !self.unknown.is_empty() {
            out.push_str(&format!(
                "{} notes without a lesson stay in \"{}\".\n",
                self.unknown.len(),
                self.deck
            ));
        }
        out
    }
}

/// Moves the cards into lesson sub-decks, locks every lesson after
/// `unlocked_through` (default: only the first lesson open) and sets the
/// parent's preset to gather new cards deck by deck.
pub fn apply_split(col: &mut Collection, plan: &Plan, unlocked_through: Option<u32>) -> Result<()> {
    if plan.lessons.is_empty() {
        bail!("nothing to split");
    }
    let first = *plan.lessons.keys().next().unwrap();
    let open_through = unlocked_through.unwrap_or(first);
    for (n, nids) in &plan.lessons {
        let mut deck = col.get_or_create_normal_deck(&lesson_deck_name(&plan.deck, *n))?;
        let ids: Vec<String> = nids.iter().map(|n| n.0.to_string()).collect();
        let mut cids = Vec::new();
        for chunk in ids.chunks(500) {
            let search = format!("nid:{}", chunk.join(","));
            cids.extend(col.search_cards(search.as_str(), SortMode::NoOrder)?);
        }
        col.set_deck(&cids, deck.id)?;
        set_limit(&mut deck, *n > open_through);
        col.update_deck(&mut deck)?;
    }
    gather_by_deck(col, plan.deck_id)?;
    Ok(())
}

fn set_limit(deck: &mut anki::prelude::Deck, locked: bool) {
    if let DeckKind::Normal(normal) = &mut deck.kind {
        normal.new_limit = if locked { Some(0) } else { None };
        // A limit for today only would override ours.
        normal.new_limit_today = None;
    }
}

fn is_locked(deck: &anki::prelude::Deck) -> bool {
    matches!(&deck.kind, DeckKind::Normal(n) if n.new_limit == Some(0))
}

/// New cards come from the lesson decks in order (L01 before L02).
fn gather_by_deck(col: &mut Collection, deck_id: DeckId) -> Result<()> {
    let current = col.get_deck_configs_for_update(deck_id)?;
    let own = current
        .current_deck
        .as_ref()
        .map(|d| d.config_id)
        .context("no preset")?;
    let mut configs: Vec<DeckConfig> = current
        .all_config
        .into_iter()
        .filter_map(|c| c.config.map(Into::into))
        .collect();
    // The last config is the one the deck keeps.
    let pos = configs
        .iter()
        .position(|c| c.id.0 == own)
        .context("preset not found")?;
    let mut conf = configs.remove(pos);
    if conf.inner.new_card_gather_priority == NewCardGatherPriority::Deck as i32 {
        return Ok(());
    }
    conf.inner.new_card_gather_priority = NewCardGatherPriority::Deck as i32;
    configs.push(conf);
    let fsrs = col.get_config_bool(BoolKey::Fsrs);
    col.update_deck_configs(UpdateDeckConfigsRequest {
        target_deck_id: deck_id,
        configs,
        removed_config_ids: vec![],
        mode: UpdateDeckConfigsMode::Normal,
        card_state_customizer: col.get_config_string(anki::config::StringKey::CardStateCustomizer),
        limits: current
            .current_deck
            .and_then(|d| d.limits)
            .unwrap_or(Limits::default()),
        new_cards_ignore_review_limit: col.get_config_bool(BoolKey::NewCardsIgnoreReviewLimit),
        apply_all_parent_limits: col.get_config_bool(BoolKey::ApplyAllParentLimits),
        fsrs,
        fsrs_reschedule: false,
        fsrs_health_check: col.get_config_bool(BoolKey::FsrsHealthCheck),
    })?;
    Ok(())
}

/// State of one lesson deck.
#[derive(Clone, Debug, PartialEq)]
pub struct Lesson {
    pub deck_id: DeckId,
    pub number: u32,
    /// Full deck name, e.g. "Japanisch::Lektion 04".
    pub name: String,
    pub locked: bool,
    pub known: usize,
    pub total: usize,
}

impl Lesson {
    pub fn share(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.known as f32 / self.total as f32
        }
    }
}

/// All lesson decks, grouped by parent deck, in lesson order.
pub fn lessons(col: &mut Collection, gate: Gate) -> Result<BTreeMap<String, Vec<Lesson>>> {
    let known_search = if col.get_config_bool(BoolKey::Fsrs) {
        format!("prop:s>={}", gate.days)
    } else {
        format!("prop:ivl>={}", gate.days)
    };
    let mut groups: BTreeMap<String, Vec<Lesson>> = BTreeMap::new();
    for (id, name) in col.get_all_normal_deck_names(false)? {
        let Some((parent, leaf)) = name.rsplit_once("::") else {
            continue;
        };
        let Some(c) = LESSON_DECK.captures(leaf) else {
            continue;
        };
        let number: u32 = c[1].parse()?;
        let deck = col.get_deck(id)?.context("deck vanished")?;
        let base = format!("{} -is:suspended", deck_search(&name));
        let total = col.search_cards(base.as_str(), SortMode::NoOrder)?.len();
        let known = col
            .search_cards(format!("{base} {known_search}").as_str(), SortMode::NoOrder)?
            .len();
        groups.entry(parent.to_string()).or_default().push(Lesson {
            deck_id: id,
            number,
            name: name.clone(),
            locked: is_locked(&deck),
            known,
            total,
        });
    }
    for list in groups.values_mut() {
        list.sort_by_key(|l| l.number);
    }
    Ok(groups)
}

/// Unlocks each locked lesson whose predecessor is open and known well
/// enough. Returns messages for what was opened.
pub fn unlock_ready(col: &mut Collection, gate: Gate) -> Result<Vec<String>> {
    let mut msgs = Vec::new();
    for list in lessons(col, gate)?.into_values() {
        for i in 1..list.len() {
            let (prev, cur) = (&list[i - 1], &list[i]);
            if !cur.locked {
                continue;
            }
            if prev.locked || prev.share() < gate.share {
                break;
            }
            set_locked(col, cur.deck_id, false)?;
            msgs.push(format!(
                "{} unlocked: {:.0} % of {} known.",
                cur.name,
                prev.share() * 100.0,
                leaf(&prev.name)
            ));
            // The new lesson starts unknown, so the chain stops here.
            break;
        }
    }
    Ok(msgs)
}

/// Locks or opens a lesson deck and every deck below it (e.g. a lesson's
/// "Zusatzvokabular"): Anki applies a deck's new card limit only to its own
/// cards when you study a parent deck, so sub-decks need the limit too.
pub fn set_locked(col: &mut Collection, deck_id: DeckId, locked: bool) -> Result<()> {
    let name = col
        .get_deck(deck_id)?
        .context("deck vanished")?
        .human_name();
    let prefix = format!("{name}::");
    for (id, n) in col.get_all_normal_deck_names(false)? {
        if id == deck_id || n.starts_with(&prefix) {
            let mut deck = (*col.get_deck(id)?.context("deck vanished")?).clone();
            set_limit(&mut deck, locked);
            col.update_deck(&mut deck)?;
        }
    }
    Ok(())
}

/// Opens `deck_id` and every lesson before it, or locks it and every lesson
/// after it (the lesson key in the deck list).
pub fn toggle(col: &mut Collection, gate: Gate, deck_id: DeckId) -> Result<Option<String>> {
    for list in lessons(col, gate)?.into_values() {
        let Some(pos) = list.iter().position(|l| l.deck_id == deck_id) else {
            continue;
        };
        let lock = !list[pos].locked;
        let range: Vec<&Lesson> = if lock {
            list[pos..].iter().collect()
        } else {
            list[..=pos].iter().collect()
        };
        for l in range {
            // Also when the lesson itself is right already: its sub-decks
            // may not be.
            set_locked(col, l.deck_id, lock)?;
        }
        let name = &list[pos].name;
        return Ok(Some(if lock {
            format!("Locked {name} and the lessons after it.")
        } else {
            format!("Opened {name} and the lessons before it.")
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_lessons_in_tags() {
        for (tag, n) in [
            ("L04", 4),
            ("l4", 4),
            ("Lesson_04", 4),
            ("lektion-12", 12),
            ("MNN::Lesson::07", 7),
            ("Minna::25", 25),
            ("第3課", 3),
            ("3課", 3),
            ("minna_no_nihongo_L10", 10),
            ("ch.2", 2),
        ] {
            assert_eq!(lesson_of(&[], &tags(&[tag])).map(|l| l.0), Some(n), "{tag}");
        }
        for tag in ["N5", "verb", "JLPT_N4", "minna_no_nihongo", "2nd_edition"] {
            assert_eq!(lesson_of(&[], &tags(&[tag])), None, "{tag}");
        }
    }

    #[test]
    fn fields_win_over_tags() {
        let fields = [("Kanji", "猫"), ("Lesson", "<b>Lektion 5</b>")];
        assert_eq!(lesson_of(&fields, &tags(&["L04"])).map(|l| l.0), Some(5));
        let fields = [("Kanji", "猫"), ("Meaning", "Katze 3")];
        assert_eq!(lesson_of(&fields, &tags(&[])), None);
    }

    #[test]
    fn split_and_unlock() {
        use anki::collection::CollectionBuilder;
        let dir = std::env::temp_dir().join(format!("kana-anki-lessons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("demo.anki2");
        crate::collection::make_demo(&path).unwrap();
        let mut col = CollectionBuilder::new(&path).build().unwrap();
        let gate = Gate {
            share: 0.8,
            days: 7,
        };

        let plan = plan_split(&mut col, "Japanisch::Vokabeln").unwrap();
        let counts: Vec<(u32, usize)> = plan.lessons.iter().map(|(n, v)| (*n, v.len())).collect();
        assert_eq!(counts, vec![(1, 4), (2, 3), (3, 3)]);
        assert_eq!(plan.unknown.len(), 1); // the reversed Katze note
        apply_split(&mut col, &plan, None).unwrap();
        // With FSRS (the demo's setting) the prop:s search works.
        assert_eq!(
            lessons(&mut col, gate).unwrap()["Japanisch::Vokabeln"].len(),
            3
        );
        // Without FSRS, "known" means an interval of at least `days`.
        col.set_config_bool(BoolKey::Fsrs, false, false).unwrap();

        let list = &lessons(&mut col, gate).unwrap()["Japanisch::Vokabeln"];
        let locked: Vec<bool> = list.iter().map(|l| l.locked).collect();
        assert_eq!(locked, vec![false, true, true]);

        // New cards only come from L01.
        let did = col.get_deck_id("Japanisch::Vokabeln").unwrap().unwrap();
        col.set_current_deck(did).unwrap();
        let q = col.get_queued_cards(100, false).unwrap();
        // 4 from L01 plus the 2 cards of the note without a lesson.
        assert_eq!(q.new_count, 6);

        // Not known yet: nothing opens.
        assert!(unlock_ready(&mut col, gate).unwrap().is_empty());
        // Know all of L01: L02 opens, L03 stays locked.
        let l01 = col
            .search_cards("\"deck:Japanisch::Vokabeln::L01\"", SortMode::NoOrder)
            .unwrap();
        col.set_due_date(&l01, "10!", None).unwrap();
        let msgs = unlock_ready(&mut col, gate).unwrap();
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        let list = &lessons(&mut col, gate).unwrap()["Japanisch::Vokabeln"];
        assert_eq!(
            list.iter().map(|l| l.locked).collect::<Vec<_>>(),
            vec![false, false, true]
        );
        assert_eq!(list[0].share(), 1.0);

        // A sub-deck of a lesson ("Zusatzvokabular") follows its lesson.
        let extra = col
            .get_or_create_normal_deck("Japanisch::Vokabeln::L03::Extra")
            .unwrap();
        let basic = col.get_notetype_by_name("Basic").unwrap().unwrap();
        let mut note = basic.new_note();
        note.set_field(0, "犬").unwrap();
        col.add_note(&mut note, extra.id).unwrap();

        // Locking L02 locks what follows; opening L03 opens what is before.
        toggle(&mut col, gate, list[1].deck_id).unwrap();
        col.set_current_deck(did).unwrap();
        // L01 is in review now: only the 2 cards without a lesson are new,
        // not the extra card of L03.
        assert_eq!(col.get_queued_cards(100, false).unwrap().new_count, 2);
        let after = &lessons(&mut col, gate).unwrap()["Japanisch::Vokabeln"];
        assert_eq!(
            after.iter().map(|l| l.locked).collect::<Vec<_>>(),
            vec![false, true, true]
        );
        toggle(&mut col, gate, list[2].deck_id).unwrap();
        let after = &lessons(&mut col, gate).unwrap()["Japanisch::Vokabeln"];
        assert!(after.iter().all(|l| !l.locked));

        col.close(None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lesson_deck_names() {
        for (name, n) in [
            ("L01", 1),
            ("L26", 26),
            ("Lektion 01", 1),
            ("lektion_25", 25),
            ("Lesson 4", 4),
            ("第4課", 4),
        ] {
            let c = LESSON_DECK
                .captures(name)
                .unwrap_or_else(|| panic!("{name}"));
            assert_eq!(c[1].parse::<u32>().unwrap(), n);
        }
        for name in ["Zahlen", "Zusatzvokabular", "Lektionen", "Kana"] {
            assert!(!LESSON_DECK.is_match(name), "{name}");
        }
    }

    #[test]
    fn deck_search_escapes() {
        assert_eq!(deck_search("a_b*c"), r#""deck:a\_b\*c""#);
    }
}
