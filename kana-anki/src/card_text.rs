//! Turning rendered card HTML into terminal text.

use std::sync::LazyLock;

use regex::Regex;

static STYLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<(style|script)\b.*?</(style|script)\s*>").unwrap());
static ANSWER_HR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<hr[^>]*\bid\s*=\s*["']?answer["']?[^>]*>"#).unwrap());
static RT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<rt[^>]*>(.*?)</rt\s*>").unwrap());
static RP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<rp[^>]*>.*?</rp\s*>").unwrap());
static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
static HR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<hr\b[^>]*>").unwrap());
static BREAK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<br\s*/?>|</?(div|p|li|tr|h[1-6]|ul|ol|table|section|blockquote)\b[^>]*>")
        .unwrap()
});
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").unwrap());
static AV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(anki:play:[^\]]*|sound:[^\]]*)\]").unwrap());
static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);").unwrap());
static READING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]").unwrap());
/// Anki's furigana syntax: base text up to the previous space, then the
/// reading in brackets: "日本語[にほんご]", " 四[よん]".
static RUBY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([^\s\[\]\x{E000}]+)\[([^\]]*)\]").unwrap());
static RUBY_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<ruby\b[^>]*>").unwrap());

/// Marks where a <ruby> element started, so its reading covers only its own
/// base: "~から<ruby>来<rt>き</rt></ruby>" must put き over 来, not over
/// "~から来". Never shown.
const RUBY_START: char = '\u{E000}';

/// One side of a card, ready for the terminal.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Side {
    /// Short Japanese text to show large (first line of the side), if any,
    /// still with its furigana ("四[よん]").
    pub big: Option<String>,
    /// The remaining lines, also with furigana where the card has them.
    pub lines: Vec<String>,
}

/// Splits the rendered answer into the part after `<hr id=answer>`. Cards
/// without that marker show the whole answer.
pub fn answer_only(answer_html: &str) -> (&str, bool) {
    match ANSWER_HR.find(answer_html) {
        Some(m) => (&answer_html[m.end()..], true),
        None => (answer_html, false),
    }
}

pub fn side(html: &str) -> Side {
    let lines = html_to_lines(html);
    let mut big = None;
    let mut rest = Vec::new();
    for line in lines {
        if big.is_none() && rest.is_empty() && is_big_candidate(&line) {
            big = Some(line);
        } else {
            rest.push(line);
        }
    }
    Side { big, lines: rest }
}

fn is_big_candidate(line: &str) -> bool {
    let plain = READING.replace_all(line, "").replace(RUBY_START, "");
    let n = plain.chars().count();
    // Mixed lines like "にほんご – Japanisch" stay text.
    n > 0
        && n <= 16
        && plain.chars().any(is_japanese)
        && !plain.chars().any(|c| c.is_alphabetic() && !is_japanese(c))
}

/// Splits a line into text and furigana: "四[よん] / 四[し]" becomes
/// [("四", "よん"), (" / ", -), ("四", "し")]. A "[" with nothing before it
/// (like "[image]") stays text.
pub fn ruby_segments(line: &str) -> Vec<(String, Option<String>)> {
    let mut segs: Vec<(String, Option<String>)> = Vec::new();
    let mut last = 0;
    for c in RUBY.captures_iter(line) {
        let m = c.get(0).unwrap();
        let text = line[last..m.start()].replace(RUBY_START, "");
        let mut text = text.as_str();
        // The space that only marks where a ruby group starts (Anki drops
        // it): "日本語を 勉強[べんきょう]" reads "日本語を勉強". Spaces next to
        // other text ("四 / 四") stay.
        if let Some(before) = text.strip_suffix(' ') {
            if before.chars().last().is_some_and(is_japanese) {
                text = before;
            }
        }
        if !text.is_empty() {
            segs.push((text.to_string(), None));
        }
        let reading = c[2].trim();
        segs.push((
            c[1].to_string(),
            (!reading.is_empty()).then(|| reading.to_string()),
        ));
        last = m.end();
    }
    let rest = line[last..].replace(RUBY_START, "");
    if !rest.is_empty() {
        segs.push((rest, None));
    }
    segs
}

pub fn is_japanese(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30ff}' // hiragana, katakana
        | '\u{3400}'..='\u{4dbf}' // CJK extension A
        | '\u{4e00}'..='\u{9fff}' // CJK unified
        | '\u{f900}'..='\u{faff}' // compatibility ideographs
        | '\u{ff66}'..='\u{ff9f}' // half-width katakana
        | '\u{3005}' | '\u{3006}' | '\u{3007}' // 々 〆 〇
    )
}

pub fn html_to_lines(html: &str) -> Vec<String> {
    let s = STYLE.replace_all(html, "");
    let s = RP.replace_all(&s, "");
    // Furigana as 漢字[かんじ], the way Anki fields write it.
    let s = RT.replace_all(&s, "[$1]");
    let s = RUBY_OPEN.replace_all(&s, RUBY_START.to_string().as_str());
    let s = IMG.replace_all(&s, "[image]");
    let s = HR.replace_all(&s, "\n───\n");
    let s = BREAK.replace_all(&s, "\n");
    let s = TAG.replace_all(&s, "");
    let s = AV.replace_all(&s, "");
    let s = decode_entities(&s);

    let mut out: Vec<String> = Vec::new();
    for raw in s.lines() {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        // After a space or at the start, the reading cannot reach further
        // left anyway: drop the marker there.
        let line = line
            .replace(&format!(" {RUBY_START}"), " ")
            .trim_start_matches(RUBY_START)
            .to_string();
        // Block tags in a row would leave blank lines; the screen is
        // small, so drop them all.
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    ENTITY
        .replace_all(s, |c: &regex::Captures| {
            let e = &c[1];
            let ch = if let Some(hex) = e.strip_prefix("#x") {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = e.strip_prefix('#') {
                dec.parse().ok().and_then(char::from_u32)
            } else {
                match e {
                    "nbsp" => Some(' '),
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "shy" => Some('\u{ad}'),
                    _ => None,
                }
            };
            ch.map(String::from).unwrap_or_else(|| c[0].to_string())
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_style_and_tags() {
        let html = "<style>.card{color:red}</style><div>猫</div><div>ねこ &amp; <b>Katze</b></div>";
        assert_eq!(html_to_lines(html), vec!["猫", "ねこ & Katze"]);
    }

    #[test]
    fn big_line_is_first_short_japanese_line() {
        let s = side("<style>x</style>今日<br>Heute");
        assert_eq!(s.big.as_deref(), Some("今日"));
        assert_eq!(s.lines, vec!["Heute"]);
        assert_eq!(side("Katze").big, None);
        assert_eq!(side("にほんご – Japanisch").big, None);
        assert_eq!(side("今日はいい天気ですね。とても暑いですけど").big, None);
    }

    #[test]
    fn furigana_stays_with_the_big_text() {
        // Anki's {{furigana:}} output: the reading belongs to 来 alone.
        let s = side("~から<ruby><rb>来</rb><rt>き</rt></ruby>ました｡");
        let segs = ruby_segments(s.big.as_deref().unwrap());
        assert_eq!(
            segs,
            vec![
                ("~から".to_string(), None),
                ("来".to_string(), Some("き".to_string())),
                ("ました｡".to_string(), None),
            ]
        );
        let s = side("<ruby>猫<rt>ねこ</rt></ruby>");
        assert_eq!(s.big.as_deref(), Some("猫[ねこ]"));
        assert!(s.lines.is_empty());
        let s = side("四[よん] / 四[し]");
        assert_eq!(s.big.as_deref(), Some("四[よん] / 四[し]"));
    }

    #[test]
    fn splits_furigana() {
        let seg = |b: &str, r: Option<&str>| (b.to_string(), r.map(str::to_string));
        assert_eq!(
            ruby_segments("四[よん] / 四[し]"),
            vec![
                seg("四", Some("よん")),
                seg(" / ", None),
                seg("四", Some("し"))
            ]
        );
        assert_eq!(
            ruby_segments("日本語[にほんご]を 勉強[べんきょう]する"),
            vec![
                seg("日本語", Some("にほんご")),
                seg("を", None),
                seg("勉強", Some("べんきょう")),
                seg("する", None)
            ]
        );
        assert_eq!(ruby_segments("[image] x"), vec![seg("[image] x", None)]);
    }

    #[test]
    fn answer_split() {
        let (a, split) = answer_only("Q<hr id=answer>A");
        assert!(split);
        assert_eq!(a, "A");
        assert_eq!(answer_only("only").0, "only");
    }

    #[test]
    fn sound_and_entities() {
        assert_eq!(
            html_to_lines("水[anki:play:q:0]&nbsp;&#x6C34;&#27700;&bogus;"),
            vec!["水 水水&bogus;"]
        );
    }
}
