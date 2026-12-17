//! The terminal interface: deck list and review screen.

use std::collections::{HashMap, HashSet};
use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use ab_glyph::FontArc;
use anki::prelude::{CardId, Collection, DeckId, Op, TimestampMillis, TimestampSecs};
use anki::scheduler::answering::{CardAnswer, Rating};
use anki::scheduler::states::SchedulingStates;
use anki_proto::decks::DeckTreeNode;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::{cursor, execute, queue, terminal};
use unicode_width::UnicodeWidthStr;

use crate::card_text::{self, Side};
use crate::glyphs;
use crate::kitty::{self, GraphicsMode};

pub struct Options {
    pub graphics: GraphicsMode,
    pub font: FontArc,
    pub color: [u8; 3],
    /// The colour follows the terminal's background (no --text-color).
    pub auto_color: bool,
    pub gate: crate::lessons::Gate,
    pub note: String,
    /// Plays the cards' sounds; None without a player (or with --no-audio).
    pub player: Option<crate::audio::Player>,
    /// False with --no-audio: then a missing player is not worth a word.
    pub audio_wanted: bool,
}

pub fn run(mut col: Collection, opts: Options) -> Result<()> {
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(out, terminal::EnterAlternateScreen, cursor::Hide)?;
    let result = App::new(opts).run(&mut col, &mut out);
    let _ = execute!(
        out,
        Print(kitty::DELETE_ALL),
        cursor::Show,
        terminal::LeaveAlternateScreen
    );
    let _ = terminal::disable_raw_mode();
    let closed = col.close(None).map_err(anyhow::Error::from);
    result.and(closed)
}

struct DeckRow {
    id: DeckId,
    name: String,
    level: u32,
    lesson: Option<crate::lessons::Lesson>,
    has_children: bool,
    collapsed: bool,
    new: u32,
    learn: u32,
    review: u32,
}

struct Card {
    id: CardId,
    states: SchedulingStates,
    kind: Kind,
    question: Side,
    answer: Side,
    /// Sound files of the question and of the answer part.
    q_sounds: Vec<String>,
    a_sounds: Vec<String>,
    labels: Vec<String>,
    shown_at: Instant,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    New,
    Learning,
    Review,
}

struct Review {
    deck_id: DeckId,
    deck_name: String,
    card: Option<Card>,
    revealed: bool,
    counts: (usize, usize, usize),
    reviewed: usize,
}

#[allow(clippy::large_enum_variant)]
enum Screen {
    Decks,
    Review(Review),
}

struct App {
    opts: Options,
    screen: Screen,
    decks: Vec<DeckRow>,
    selected: usize,
    /// Decks whose children are hidden; starts from Anki's own setting.
    collapsed: Option<HashSet<DeckId>>,
    message: Option<String>,
    /// Rendered Kitty escapes by (text, cols, rows, cell size).
    images: HashMap<(String, u16, u16, (u16, u16)), String>,
    /// Size of the large Japanese text, 1.0 = default; + and - change it.
    scale: f32,
    /// A deck waiting for "y" to be deleted: id, name, card count.
    confirm_delete: Option<(DeckId, String, usize)>,
}

const SCALE_MIN: f32 = 0.5;
const SCALE_MAX: f32 = 3.0;
const SCALE_STEP: f32 = 0.25;

/// The chosen text size lives in kana-anki's data folder as `text-scale`.
fn scale_file() -> Option<std::path::PathBuf> {
    crate::collection::data_dir()
        .ok()
        .map(|d| d.join("text-scale"))
}

fn load_scale() -> f32 {
    scale_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(1.0, |v| v.clamp(SCALE_MIN, SCALE_MAX))
}

fn save_scale(scale: f32) {
    if let Some(p) = scale_file() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, format!("{scale}\n"));
    }
}

/// Rows for the large text: the default for this terminal height times the
/// chosen scale, at least one row and at most half the screen.
fn big_rows(default: u16, scale: f32, rows: u16) -> u16 {
    ((default as f32 * scale).round() as u16).clamp(1, (rows / 2).max(1))
}

/// Cell size in pixels; Windows consoles report none, so guess.
fn cell_size() -> (u16, u16) {
    match terminal::window_size() {
        Ok(ws) if ws.width > 0 && ws.columns > 0 && ws.rows > 0 => {
            (ws.width / ws.columns, ws.height / ws.rows)
        }
        _ => (10, 20),
    }
}

impl App {
    fn new(opts: Options) -> Self {
        App {
            opts,
            screen: Screen::Decks,
            decks: Vec::new(),
            selected: 0,
            collapsed: None,
            message: None,
            images: HashMap::new(),
            scale: load_scale(),
            confirm_delete: None,
        }
    }

    fn run(&mut self, col: &mut Collection, out: &mut Stdout) -> Result<()> {
        self.load_decks(col)?;
        loop {
            self.draw(out)?;
            // With nothing to show, look again every few seconds: learning
            // cards become due while you wait.
            let waiting = matches!(&self.screen, Screen::Review(r) if r.card.is_none());
            if waiting && !event::poll(Duration::from_secs(5))? {
                self.reload_review(col)?;
                continue;
            }
            match event::read()? {
                Event::Key(key)
                    if key.kind != KeyEventKind::Release && !self.on_key(col, key)? =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    fn load_decks(&mut self, col: &mut Collection) -> Result<()> {
        // Open lessons whose predecessor is known well enough.
        let opened = crate::lessons::unlock_ready(col, self.opts.gate)?;
        if !opened.is_empty() {
            self.message = Some(opened.join(" "));
        }
        let lessons: HashMap<DeckId, crate::lessons::Lesson> =
            crate::lessons::lessons(col, self.opts.gate)?
                .into_values()
                .flatten()
                .map(|l| (l.deck_id, l))
                .collect();
        let tree = col.deck_tree(Some(TimestampSecs::now()))?;
        let collapsed = self.collapsed.get_or_insert_with(|| {
            let mut set = HashSet::new();
            collect_collapsed(&tree, &mut set);
            set
        });
        self.decks.clear();
        flatten(&tree, collapsed, &mut self.decks);
        for row in &mut self.decks {
            row.lesson = lessons.get(&row.id).cloned();
        }
        self.selected = self.selected.min(self.decks.len().saturating_sub(1));
        Ok(())
    }

    /// Handles a key; returns false to quit.
    fn on_key(&mut self, col: &mut Collection, key: KeyEvent) -> Result<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(false);
        }
        self.message = None;
        if let Some((id, name, _)) = self.confirm_delete.take() {
            if key.code == KeyCode::Char('y') {
                let cards = col.remove_decks_and_child_decks(&[id])?.output;
                self.load_decks(col)?;
                self.message = Some(format!(
                    "Deleted \"{name}\" ({cards} cards). u undoes it while kana-anki is open."
                ));
            } else {
                self.message = Some("Not deleted.".into());
            }
            return Ok(true);
        }
        if let KeyCode::Char(c @ ('+' | '=' | '-')) = key.code {
            let step = if c == '-' { -SCALE_STEP } else { SCALE_STEP };
            self.scale = (self.scale + step).clamp(SCALE_MIN, SCALE_MAX);
            save_scale(self.scale);
            self.message = Some(if self.opts.graphics == GraphicsMode::Kitty {
                format!("Japanese text size {:.0} %", self.scale * 100.0)
            } else {
                "Text size needs Kitty graphics; this terminal shows plain text \
                 (tmux? try --graphics kitty)."
                    .to_string()
            });
            return Ok(true);
        }
        let review = match &self.screen {
            Screen::Decks => None,
            Screen::Review(r) => Some((r.card.is_some(), r.revealed)),
        };
        let Some((has_card, revealed)) = review else {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(false),
                KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.selected + 1 < self.decks.len() {
                        self.selected += 1;
                    }
                }
                KeyCode::Char('r') => self.load_decks(col)?,
                KeyCode::Char('D') => {
                    if let Some(row) = self.decks.get(self.selected) {
                        let id = row.id;
                        let name = col
                            .get_deck(id)?
                            .map(|d| d.human_name())
                            .unwrap_or_else(|| row.name.clone());
                        let search = crate::lessons::deck_search(&name);
                        let cards = col
                            .search_cards(search.as_str(), anki::search::SortMode::NoOrder)?
                            .len();
                        self.confirm_delete = Some((id, name, cards));
                    }
                }
                KeyCode::Char('u') => {
                    if matches!(col.can_undo(), Some(Op::RemoveDeck)) {
                        col.undo()?;
                        self.load_decks(col)?;
                        self.message = Some("Deck restored.".into());
                    } else {
                        self.message = Some("Nothing to undo.".into());
                    }
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Char('h') | KeyCode::Char('l') => {
                    if let (Some(row), Some(set)) =
                        (self.decks.get(self.selected), &mut self.collapsed)
                    {
                        let collapse = matches!(key.code, KeyCode::Left | KeyCode::Char('h'));
                        if row.has_children {
                            if collapse {
                                set.insert(row.id);
                            } else {
                                set.remove(&row.id);
                            }
                            self.load_decks(col)?;
                        }
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(row) = self.decks.get(self.selected) {
                        let id = row.id;
                        let msg = crate::lessons::toggle(col, self.opts.gate, id)?;
                        self.load_decks(col)?;
                        self.message = Some(msg.unwrap_or_else(|| {
                            "Only lesson decks (L01, L02, …) can be opened or locked.".into()
                        }));
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => self.start_review(col)?,
                _ => {}
            }
            return Ok(true);
        };
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if let Some(p) = &mut self.opts.player {
                    p.stop();
                }
                self.screen = Screen::Decks;
                self.load_decks(col)?;
            }
            KeyCode::Char('u') => self.undo(col)?,
            KeyCode::Char('r') if has_card => self.play_sounds(revealed, false),
            KeyCode::Char('r') => self.reload_review(col)?,
            _ if !has_card => {}
            KeyCode::Char(' ') | KeyCode::Enter if !revealed => {
                if let Screen::Review(r) = &mut self.screen {
                    r.revealed = true;
                }
                self.follow_background();
                self.play_sounds(true, true);
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.answer(col, Rating::Good)?,
            KeyCode::Char('1') if revealed => self.answer(col, Rating::Again)?,
            KeyCode::Char('2') if revealed => self.answer(col, Rating::Hard)?,
            KeyCode::Char('3') if revealed => self.answer(col, Rating::Good)?,
            KeyCode::Char('4') if revealed => self.answer(col, Rating::Easy)?,
            _ => {}
        }
        Ok(true)
    }

    fn start_review(&mut self, col: &mut Collection) -> Result<()> {
        let Some(row) = self.decks.get(self.selected) else {
            return Ok(());
        };
        let name = col
            .get_deck(row.id)?
            .map(|d| d.human_name())
            .unwrap_or_else(|| row.name.clone());
        self.screen = Screen::Review(Review {
            deck_id: row.id,
            deck_name: name,
            card: None,
            revealed: false,
            counts: (0, 0, 0),
            reviewed: 0,
        });
        self.reload_review(col)
    }

    fn undo(&mut self, col: &mut Collection) -> Result<()> {
        if !matches!(col.can_undo(), Some(Op::AnswerCard)) {
            self.message = Some("Nothing to undo.".into());
            return Ok(());
        }
        col.undo()?;
        if let Screen::Review(r) = &mut self.screen {
            r.reviewed = r.reviewed.saturating_sub(1);
        }
        self.reload_review(col)?;
        self.message = Some("Undid the last answer.".into());
        Ok(())
    }

    fn answer(&mut self, col: &mut Collection, rating: Rating) -> Result<()> {
        let Screen::Review(r) = &mut self.screen else {
            return Ok(());
        };
        let Some(card) = r.card.take() else {
            return Ok(());
        };
        let new_state = match rating {
            Rating::Again => card.states.again,
            Rating::Hard => card.states.hard,
            Rating::Good => card.states.good,
            Rating::Easy => card.states.easy,
        };
        col.answer_card(&mut CardAnswer {
            card_id: card.id,
            current_state: card.states.current,
            new_state,
            rating,
            answered_at: TimestampMillis::now(),
            milliseconds_taken: card.shown_at.elapsed().as_millis().min(u32::MAX as u128) as u32,
            custom_data: None,
            from_queue: true,
        })?;
        r.reviewed += 1;
        self.reload_review(col)
    }

    fn reload_review(&mut self, col: &mut Collection) -> Result<()> {
        let Screen::Review(r) = &mut self.screen else {
            return Ok(());
        };
        col.set_current_deck(r.deck_id)?;
        let queued = col.get_queued_cards(1, false)?;
        r.counts = (queued.new_count, queued.learning_count, queued.review_count);
        r.revealed = false;
        r.card = None;
        if let Some(qc) = queued.cards.into_iter().next() {
            let id = qc.card.id();
            let rendered = col.render_existing_card(id, false, false)?;
            let question = card_text::side(&rendered.question());
            let q_sounds = crate::audio::sounds(&rendered.question());
            let full_answer = rendered.answer();
            let (answer_html, split) = card_text::answer_only(&full_answer);
            // The whole answer: {{FrontSide}} leaves out the question's sounds, and
            // templates often put the audio above the answer line.
            let a_sounds = crate::audio::sounds(&full_answer);
            let mut answer = card_text::side(answer_html);
            if !split && answer.big.is_none() && answer.lines == question.lines {
                answer = Side::default();
            }
            let labels = col.describe_next_states(&qc.states)?;
            // QueueEntryKind is not exported by rslib; its Debug name is.
            let kind = match format!("{:?}", qc.kind).as_str() {
                "New" => Kind::New,
                "Learning" => Kind::Learning,
                _ => Kind::Review,
            };
            r.card = Some(Card {
                id,
                states: qc.states,
                kind,
                question,
                answer,
                q_sounds,
                a_sounds,
                labels,
                shown_at: Instant::now(),
            });
            self.follow_background();
            self.play_sounds(false, true);
        } else if let Some(p) = &mut self.opts.player {
            p.stop();
        }
        Ok(())
    }

    /// Picks the text colour again if the terminal's background changed
    /// (light by day, dark at night).
    fn follow_background(&mut self) {
        if !self.opts.auto_color || self.opts.graphics != GraphicsMode::Kitty {
            return;
        }
        let Some(bg) = kitty::background() else {
            return;
        };
        let color = kitty::text_color_for(Some(bg));
        if color != self.opts.color {
            self.opts.color = color;
            self.images.clear();
        }
    }

    /// Plays the question's sounds, or the answer's. Right after turning
    /// the card (`fresh`), the question's sounds are not played again.
    fn play_sounds(&mut self, answer: bool, fresh: bool) {
        let Screen::Review(r) = &self.screen else {
            return;
        };
        let Some(card) = &r.card else { return };
        let files = match (answer, fresh) {
            (false, _) => card.q_sounds.clone(),
            (true, false) => card.a_sounds.clone(),
            (true, true) => crate::audio::without(&card.a_sounds, &card.q_sounds),
        };
        let files = &files;
        if files.is_empty() {
            if let Some(p) = &mut self.opts.player {
                p.stop();
            }
            return;
        }
        match &mut self.opts.player {
            Some(p) => {
                let missing = p.play(files);
                if !missing.is_empty() {
                    self.message = Some(format!(
                        "Sound not in the media folder: {}",
                        missing.join(", ")
                    ));
                }
            }
            None if self.opts.audio_wanted => {
                self.message = Some(
                    "This card has sound, but no player was found: install mpv or ffmpeg \
                     (ffplay), or use --audio-player."
                        .into(),
                );
            }
            None => {}
        }
    }

    fn has_sound(&self) -> bool {
        matches!(&self.screen, Screen::Review(r)
            if r.card.as_ref().is_some_and(|c| !c.q_sounds.is_empty() || !c.a_sounds.is_empty()))
    }

    // ---- drawing ----

    fn draw(&mut self, out: &mut Stdout) -> Result<()> {
        let (cols, rows) = terminal::size()?;
        queue!(
            out,
            Print(kitty::DELETE_ALL),
            terminal::Clear(terminal::ClearType::All),
            ResetColor,
            SetAttribute(Attribute::Reset)
        )?;
        if matches!(self.screen, Screen::Decks) {
            self.draw_decks(out, cols, rows)?;
        } else {
            self.draw_review(out, cols, rows)?;
        }
        if let Some((_, name, cards)) = &self.confirm_delete {
            let msg = format!(
                "Delete \"{name}\" with its sub-decks and {cards} cards? y = delete, any other key = keep"
            );
            put_styled(
                out,
                rows.saturating_sub(3),
                2,
                &clip(&msg, cols as usize - 4),
                Some(Color::Red),
                true,
            )?;
        } else if let Some(msg) = &self.message {
            put(out, rows.saturating_sub(3), 2, msg, Some(Color::Yellow))?;
        }
        out.flush()?;
        Ok(())
    }

    fn draw_decks(&self, out: &mut Stdout, cols: u16, rows: u16) -> Result<()> {
        put_styled(out, 0, 2, &program_name(), Some(Color::Cyan), true)?;
        // Only what needs attention (throwaway copy, import result, no
        // sound player); where the collection lives is in --help.
        if !self.opts.note.is_empty() {
            put(
                out,
                1,
                2,
                &clip(&self.opts.note, cols as usize - 4),
                Some(Color::DarkGrey),
            )?;
        }
        let count_x = cols.saturating_sub(22);
        put(out, 3, 2, "Deck", Some(Color::DarkGrey))?;
        put(
            out,
            3,
            count_x,
            "  New  Learn    Due",
            Some(Color::DarkGrey),
        )?;

        let top = 4u16;
        let visible = rows.saturating_sub(top + 2) as usize;
        let first = self.selected.saturating_sub(visible.saturating_sub(1));
        for (i, d) in self.decks.iter().enumerate().skip(first).take(visible) {
            let y = top + (i - first) as u16;
            let sel = i == self.selected;
            let marker = match (d.has_children, d.collapsed) {
                (true, true) => "▸ ",
                (true, false) => "▾ ",
                _ => "  ",
            };
            let indent = "  ".repeat(d.level.saturating_sub(1) as usize);
            let label = format!(
                "{}{indent}{marker}{}",
                if sel { "▶ " } else { "  " },
                d.name
            );
            let width = count_x.saturating_sub(3) as usize;
            let label = clip(&label, width);
            put_styled(out, y, 1, &label, None, sel)?;
            if let Some(l) = &d.lesson {
                let x = 1 + label.width() as u16 + 2;
                let pct = (l.share() * 100.0).round() as u32;
                let (text, color) = if l.locked {
                    (format!("locked · {pct}% known"), Color::DarkGrey)
                } else if l.share() >= self.opts.gate.share {
                    (format!("{pct}% known ✓"), Color::Green)
                } else {
                    (format!("{pct}% known"), Color::Yellow)
                };
                if (x as usize) + text.width() < count_x as usize {
                    put(out, y, x, &text, Some(color))?;
                }
            }
            put(
                out,
                y,
                count_x,
                &format!("{:>5}", zero_dim(d.new)),
                Some(blue(d.new)),
            )?;
            put(
                out,
                y,
                count_x + 5,
                &format!("{:>7}", zero_dim(d.learn)),
                Some(red(d.learn)),
            )?;
            put(
                out,
                y,
                count_x + 12,
                &format!("{:>7}", zero_dim(d.review)),
                Some(green(d.review)),
            )?;
        }
        put(
            out,
            rows - 1,
            2,
            "↑/↓ choose · ←/→ fold · Enter study · o open/lock lesson · D delete · +/- size · q quit",
            Some(Color::DarkGrey),
        )?;
        Ok(())
    }

    fn draw_review(&mut self, out: &mut Stdout, cols: u16, rows: u16) -> Result<()> {
        let sound = if self.has_sound() { " · r sound" } else { "" };
        let Screen::Review(r) = &self.screen else {
            return Ok(());
        };
        // Header: deck name left, counts right.
        put_styled(
            out,
            0,
            2,
            &clip(&r.deck_name, cols as usize / 2),
            Some(Color::Cyan),
            true,
        )?;
        let kind = r.card.as_ref().map(|c| c.kind);
        let counts = [
            (r.counts.0, Kind::New, Color::Blue),
            (r.counts.1, Kind::Learning, Color::Red),
            (r.counts.2, Kind::Review, Color::Green),
        ];
        let mut x = cols.saturating_sub(20);
        for (n, k, color) in counts {
            let s = format!("{n:>4} ");
            let mut st = vec![];
            if kind == Some(k) {
                st.push(Attribute::Underlined);
                st.push(Attribute::Bold);
            }
            queue!(out, cursor::MoveTo(x, 0), SetForegroundColor(color))?;
            for a in st {
                queue!(out, SetAttribute(a))?;
            }
            queue!(out, Print(s), SetAttribute(Attribute::Reset), ResetColor)?;
            x += 6;
        }

        let Some(card) = &r.card else {
            let mid = rows / 2;
            if r.counts.1 > 0 {
                center(
                    out,
                    mid - 1,
                    cols,
                    "Waiting for learning cards to become due…",
                    Some(Color::Yellow),
                )?;
                center(
                    out,
                    mid + 1,
                    cols,
                    "(checked every few seconds)",
                    Some(Color::DarkGrey),
                )?;
            } else {
                center(
                    out,
                    mid - 1,
                    cols,
                    "Congratulations! This deck is done for now.",
                    Some(Color::Green),
                )?;
                center(
                    out,
                    mid + 1,
                    cols,
                    &format!("{} cards reviewed in this session.", r.reviewed),
                    Some(Color::DarkGrey),
                )?;
            }
            put(
                out,
                rows - 1,
                2,
                "q back to decks · u undo · r refresh",
                Some(Color::DarkGrey),
            )?;
            return Ok(());
        };

        let question = card.question.clone();
        let answer = card.answer.clone();
        let revealed = r.revealed;
        let labels = card.labels.clone();

        let bottom = rows.saturating_sub(3);
        let mut y = 2u16;
        let big_q = big_rows((rows / 4).clamp(3, 8), self.scale, rows);
        y = self.draw_side(out, &question, y, big_q, cols, bottom)?;
        if revealed {
            y += 1;
            if y < bottom {
                let rule = "─".repeat(cols.saturating_sub(8) as usize);
                put(out, y, 4, &rule, Some(Color::DarkGrey))?;
            }
            y += 2;
            let big_a = big_rows((rows / 5).clamp(2, 6), self.scale, rows);
            self.draw_side(out, &answer, y, big_a, cols, bottom)?;

            let names = ["Again", "Hard", "Good", "Easy"];
            let colors = [Color::Red, Color::DarkYellow, Color::Green, Color::Blue];
            let parts: Vec<String> = names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    format!(
                        "{} {n} {}",
                        i + 1,
                        labels.get(i).map(String::as_str).unwrap_or("")
                    )
                })
                .collect();
            let total: usize = parts.iter().map(|p| p.width() + 4).sum();
            let mut x = (cols as usize).saturating_sub(total) as u16 / 2;
            for (i, p) in parts.iter().enumerate() {
                put_styled(out, rows - 2, x, &format!("[{p}]"), Some(colors[i]), i == 2)?;
                x += p.width() as u16 + 4;
            }
            put(
                out,
                rows - 1,
                2,
                &format!("1–4 rate · Space/Enter good{sound} · +/- size · u undo · q back"),
                Some(Color::DarkGrey),
            )?;
        } else {
            center(
                out,
                rows - 2,
                cols,
                "[ Space: show answer ]",
                Some(Color::White),
            )?;
            put(
                out,
                rows - 1,
                2,
                &format!("Space/Enter show answer{sound} · +/- size · u undo · q back"),
                Some(Color::DarkGrey),
            )?;
        }
        Ok(())
    }

    /// Draws one card side from row `y`; returns the next free row.
    fn draw_side(
        &mut self,
        out: &mut Stdout,
        side: &Side,
        mut y: u16,
        big_rows: u16,
        cols: u16,
        bottom: u16,
    ) -> Result<u16> {
        if let Some(big) = &side.big {
            let rows = big_rows.min(bottom.saturating_sub(y));
            if rows > 0 {
                y += self.draw_big(out, big, y, rows, cols)?;
            }
        }
        let width = cols.saturating_sub(4).max(10) as usize;
        for line in &side.lines {
            if ruby_text(line).width() <= width {
                if y >= bottom {
                    return Ok(y);
                }
                center_ruby(out, y, cols, line, false)?;
                y += 1;
                continue;
            }
            for part in wrap(&ruby_text(line), width) {
                if y >= bottom {
                    return Ok(y);
                }
                center(out, y, cols, &part, None)?;
                y += 1;
            }
        }
        Ok(y)
    }

    /// Shows `text` large: as a Kitty image if possible, else as bold text.
    fn draw_big(
        &mut self,
        out: &mut Stdout,
        text: &str,
        y: u16,
        rows: u16,
        cols: u16,
    ) -> Result<u16> {
        let font = &self.opts.font;
        let segs = card_text::ruby_segments(text);
        let all_text: String = segs
            .iter()
            .flat_map(|(b, r)| [b.as_str(), r.as_deref().unwrap_or("")])
            .collect();
        if self.opts.graphics == GraphicsMode::Kitty && glyphs::covers(font, &all_text) {
            let cell = cell_size();
            let key = (text.to_string(), cols, rows, cell);
            if !self.images.contains_key(&key) {
                let (cw, ch) = (cell.0.max(1) as f32, cell.1.max(1) as f32);
                let height = rows as f32 * ch;
                // Base size so that the line (with furigana, if any) fills
                // most of the height, then shrink to fit the width.
                let mut px = height * 0.8 / (glyphs::segments_height(&segs, 1.0));
                let max_w = (cols.saturating_sub(4)) as f32 * cw;
                let w = glyphs::segments_width(font, &segs, px);
                if w > max_w {
                    px *= max_w / w;
                }
                let img_cols =
                    ((glyphs::segments_width(font, &segs, px) / cw).ceil() as u16 + 1).min(cols);
                let img = glyphs::render_segments(
                    font,
                    &segs,
                    px,
                    (img_cols as f32 * cw) as u32,
                    height as u32,
                    self.opts.color,
                );
                self.images
                    .insert(key.clone(), kitty::place(&img, img_cols, rows));
            }
            let esc = &self.images[&key];
            let img_cols = esc
                .split("c=")
                .nth(1)
                .and_then(|s| s.split(',').next())
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(cols);
            queue!(
                out,
                cursor::MoveTo((cols.saturating_sub(img_cols)) / 2, y),
                Print(esc)
            )?;
            return Ok(rows + 1);
        }
        // Text fallback: bold, centred, with a blank line around it.
        let row = if rows >= 3 { y + 1 } else { y };
        center_ruby(out, row, cols, text, true)?;
        Ok(if rows >= 3 { 3 } else { 1 })
    }
}

fn collect_collapsed(node: &DeckTreeNode, set: &mut HashSet<DeckId>) {
    for child in &node.children {
        if child.collapsed {
            set.insert(DeckId(child.deck_id));
        }
        collect_collapsed(child, set);
    }
}

fn flatten(node: &DeckTreeNode, collapsed: &HashSet<DeckId>, out: &mut Vec<DeckRow>) {
    for child in &node.children {
        let id = DeckId(child.deck_id);
        let is_collapsed = collapsed.contains(&id);
        out.push(DeckRow {
            id,
            name: child.name.clone(),
            level: child.level,
            lesson: None,
            has_children: !child.children.is_empty(),
            collapsed: is_collapsed && !child.children.is_empty(),
            new: child.new_count,
            learn: child.learn_count,
            review: child.review_count,
        });
        if !is_collapsed {
            flatten(child, collapsed, out);
        }
    }
}

fn zero_dim(n: u32) -> String {
    n.to_string()
}
fn blue(n: u32) -> Color {
    if n > 0 {
        Color::Blue
    } else {
        Color::DarkGrey
    }
}
fn red(n: u32) -> Color {
    if n > 0 {
        Color::Red
    } else {
        Color::DarkGrey
    }
}
fn green(n: u32) -> Color {
    if n > 0 {
        Color::Green
    } else {
        Color::DarkGrey
    }
}

fn put(out: &mut Stdout, y: u16, x: u16, s: &str, color: Option<Color>) -> Result<()> {
    put_styled(out, y, x, s, color, false)
}

fn put_styled(
    out: &mut Stdout,
    y: u16,
    x: u16,
    s: &str,
    color: Option<Color>,
    bold: bool,
) -> Result<()> {
    queue!(out, cursor::MoveTo(x, y))?;
    if let Some(c) = color {
        queue!(out, SetForegroundColor(c))?;
    }
    if bold {
        queue!(out, SetAttribute(Attribute::Bold))?;
    }
    queue!(out, Print(s), SetAttribute(Attribute::Reset), ResetColor)?;
    Ok(())
}

fn center(out: &mut Stdout, y: u16, cols: u16, s: &str, color: Option<Color>) -> Result<()> {
    let s = clip(s, cols as usize);
    let x = (cols as usize).saturating_sub(s.width()) / 2;
    put(out, y, x as u16, &s, color)
}

/// A line with furigana as plain text: 四(よん).
/// The name the program was started as (e.g. "genki" if the binary was
/// renamed), else "kana-anki".
fn program_name() -> String {
    std::env::args_os()
        .next()
        .and_then(|a| {
            std::path::Path::new(&a)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "kana-anki".into())
}

fn ruby_text(line: &str) -> String {
    card_text::ruby_segments(line)
        .into_iter()
        .map(|(b, r)| match r {
            Some(r) => format!("{b}({r})"),
            None => b,
        })
        .collect()
}

/// Prints a line centred, readings in grey parentheses after their kanji:
/// 四(よん) / 四(し).
fn center_ruby(out: &mut Stdout, y: u16, cols: u16, line: &str, bold: bool) -> Result<()> {
    let plain = ruby_text(line);
    if plain.width() > cols as usize {
        return center(out, y, cols, &plain, None);
    }
    let x = (cols as usize).saturating_sub(plain.width()) / 2;
    queue!(out, cursor::MoveTo(x as u16, y))?;
    for (base, reading) in card_text::ruby_segments(line) {
        if bold {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        queue!(out, Print(base), SetAttribute(Attribute::Reset))?;
        if let Some(r) = reading {
            queue!(
                out,
                SetForegroundColor(Color::DarkGrey),
                Print(format!("({r})")),
                ResetColor
            )?;
        }
    }
    Ok(())
}

/// Cuts `s` to at most `width` display columns.
fn clip(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        w += cw;
        out.push(c);
    }
    out.push('…');
    out
}

/// Wraps at spaces where possible, else between characters (for Japanese).
fn wrap(line: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in line.split(' ') {
        let sep = if cur.is_empty() { 0 } else { 1 };
        if cur.width() + sep + word.width() <= width {
            if sep == 1 {
                cur.push(' ');
            }
            cur.push_str(word);
            continue;
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        for c in word.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if cur.width() + cw > width {
                lines.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_japanese() {
        assert_eq!(wrap("a bb ccc", 4), vec!["a bb", "ccc"]);
        assert_eq!(wrap("日本語です", 4), vec!["日本", "語で", "す"]);
        assert_eq!(wrap("", 4), vec![""]);
    }

    #[test]
    fn big_rows_follow_scale_within_bounds() {
        assert_eq!(big_rows(6, 1.0, 40), 6);
        assert_eq!(big_rows(6, 1.5, 40), 9);
        assert_eq!(big_rows(6, 0.5, 40), 3);
        assert_eq!(big_rows(6, 3.0, 24), 12); // at most half the screen
        assert_eq!(big_rows(2, 0.25, 24), 1);
    }

    #[test]
    fn clips_by_display_width() {
        assert_eq!(clip("日本語", 4), "日…");
        assert_eq!(clip("abc", 4), "abc");
    }
}
