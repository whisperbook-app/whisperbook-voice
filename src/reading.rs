//! Contracts v2.0 locale-aware intended reading text (`enfr-reading-v2`).
//!
//! Combines EN/FR cardinals, decimals, percentages, currencies, ordinals,
//! spoken English years, contextual Roman numerals, French titles in English
//! translations, dialogue dashes, and `whisperbook.pronunciation_intents`
//! while preserving exact contiguous UTF-8 byte maps (`realized_text_map`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use whisperbook_wire::{Anchor, QualityObservation, QualitySeverity, WireError};

/// Single clean-slate Contracts v2.0 EN/FR reading normalization policy.
pub const PROFILE: &str = "enfr-reading-v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PronunciationScope {
    Book,
    Anchor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PronunciationEntry {
    pub intent_id: String,
    pub written: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spoken: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipa: Option<String>,
    pub language: String,
    pub scope: PronunciationScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

pub struct Realization {
    pub text: String,
    pub segments: Vec<Value>,
    pub warnings: Vec<QualityObservation>,
}

/// Normalize baseline typography for the selected engine while keeping exact 1-to-1 UTF-8 maps.
pub fn normalize_typography(
    text: &str,
    engine: &str,
    base: usize,
) -> Result<(String, Vec<Value>), WireError> {
    if ![
        "system-say",
        "external-native",
        "diagnostic",
        "android-system-tts",
        "supertonic3",
        "piper-vits",
    ]
    .contains(&engine)
    {
        return Err(WireError::unsupported(format!("unknown engine: {engine}")));
    }
    let mut out = String::with_capacity(text.len());
    let mut segments = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        let start = out.len();
        if engine == "diagnostic" {
            out.push(c);
        } else {
            match c {
                '\u{a0}' | '\u{202f}' | '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => {
                    out.push(' ')
                }
                '\u{ad}' | '\u{200b}' | '\u{feff}' => {}
                '“' | '”' | '«' | '»' => out.push('"'),
                '’' | '‘' | 'ʼ' => out.push('\''),
                '…' => out.push_str("..."),
                _ => out.push(c),
            }
        }
        segments.push(json!({
            "reading_range": { "start": base + i, "end": base + i + c.len_utf8() },
            "engine_range": { "start": start, "end": out.len() }
        }));
    }
    Ok((out, segments))
}

fn en_small(n: u64) -> String {
    const ONES: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    if n < 20 {
        ONES[n as usize].into()
    } else if n < 100 {
        if n.is_multiple_of(10) {
            TENS[n as usize / 10].into()
        } else {
            format!("{}-{}", TENS[n as usize / 10], ONES[n as usize % 10])
        }
    } else if n.is_multiple_of(100) {
        format!("{} hundred", ONES[n as usize / 100])
    } else {
        format!("{} hundred {}", ONES[n as usize / 100], en_small(n % 100))
    }
}

fn fr_small(n: u64, terminal: bool) -> String {
    const ONES: [&str; 20] = [
        "zéro", "un", "deux", "trois", "quatre", "cinq", "six", "sept", "huit", "neuf", "dix",
        "onze", "douze", "treize", "quatorze", "quinze", "seize", "dix-sept", "dix-huit",
        "dix-neuf",
    ];
    const TENS: [&str; 7] = [
        "",
        "",
        "vingt",
        "trente",
        "quarante",
        "cinquante",
        "soixante",
    ];
    if n < 20 {
        return ONES[n as usize].into();
    }
    if n < 70 {
        let ten = TENS[n as usize / 10];
        return match n % 10 {
            0 => ten.into(),
            1 => format!("{ten} et un"),
            unit => format!("{ten}-{}", ONES[unit as usize]),
        };
    }
    if n < 80 {
        return if n == 71 {
            "soixante et onze".into()
        } else {
            format!("soixante-{}", ONES[n as usize - 60])
        };
    }
    if n < 100 {
        return if n == 80 {
            if terminal {
                "quatre-vingts".into()
            } else {
                "quatre-vingt".into()
            }
        } else {
            format!("quatre-vingt-{}", ONES[n as usize - 80])
        };
    }
    let hundreds = if n < 200 {
        "cent".into()
    } else {
        format!(
            "{} cent{}",
            ONES[n as usize / 100],
            if n.is_multiple_of(100) && terminal {
                "s"
            } else {
                ""
            }
        )
    };
    if n.is_multiple_of(100) {
        hundreds
    } else {
        format!("{hundreds} {}", fr_small(n % 100, terminal))
    }
}

fn integer(n: u64, french: bool) -> String {
    if n == 0 {
        return if french { "zéro" } else { "zero" }.into();
    }
    let scales = if french {
        [
            "", "mille", "million", "milliard", "billion", "billiard", "trillion",
        ]
    } else {
        [
            "",
            "thousand",
            "million",
            "billion",
            "trillion",
            "quadrillion",
            "quintillion",
        ]
    };
    let mut remaining = n;
    let mut chunks = vec![];
    let mut rank = 0;
    while remaining != 0 {
        let value = remaining % 1000;
        if value != 0 {
            let small = if french {
                fr_small(value, rank != 1)
            } else {
                en_small(value)
            };
            chunks.push(if rank == 0 {
                small
            } else if french && rank == 1 && value == 1 {
                "mille".into()
            } else {
                format!(
                    "{small} {}{}",
                    scales[rank],
                    if french && rank > 1 && value > 1 {
                        "s"
                    } else {
                        ""
                    }
                )
            });
        }
        rank += 1;
        remaining /= 1000;
    }
    chunks.reverse();
    chunks.join(" ")
}

fn en_ordinal(n: u64) -> Option<String> {
    if n == 0 || n > 9999 {
        return None;
    }
    let card = integer(n, false);
    let (prefix, last) = match card.rfind([' ', '-']) {
        Some(idx) => (&card[..=idx], &card[idx + 1..]),
        None => ("", card.as_str()),
    };
    let ord_last = match last {
        "one" => "first".to_string(),
        "two" => "second".to_string(),
        "three" => "third".to_string(),
        "five" => "fifth".to_string(),
        "eight" => "eighth".to_string(),
        "nine" => "ninth".to_string(),
        "twelve" => "twelfth".to_string(),
        w if w.ends_with('y') => format!("{}ieth", &w[..w.len() - 1]),
        w => format!("{w}th"),
    };
    Some(format!("{prefix}{ord_last}"))
}

fn fr_ordinal(n: u64, feminine: bool) -> Option<String> {
    if n == 0 || n > 9999 {
        return None;
    }
    if n == 1 {
        return Some(if feminine { "première" } else { "premier" }.into());
    }
    let card = integer(n, true);
    let stem = if card.ends_with("cinq") {
        format!("{card}u")
    } else if card.ends_with("neuf") {
        format!("{}v", &card[..card.len() - 1])
    } else if card.ends_with("quatre-vingts") || card.ends_with("cents") || card.ends_with('e') {
        card[..card.len() - 1].to_string()
    } else {
        card
    };
    Some(format!("{stem}ième"))
}

fn en_year_spoken(year: u64) -> Option<String> {
    if (1100..=1999).contains(&year) {
        let hi = year / 100;
        let lo = year % 100;
        if lo == 0 {
            return Some(format!("{} hundred", en_small(hi)));
        }
        if lo < 10 {
            return Some(format!("{} oh-{}", en_small(hi), en_small(lo)));
        }
        return Some(format!("{} {}", en_small(hi), en_small(lo)));
    }
    if (2010..=2099).contains(&year) {
        let lo = year % 100;
        return Some(format!("twenty {}", en_small(lo)));
    }
    None
}

fn preceding_word_lower(text: &str, pos: usize) -> String {
    text[..pos]
        .split_whitespace()
        .next_back()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphabetic())
        .to_lowercase()
}

fn is_year_context(text: &str, pos: usize) -> bool {
    matches!(
        preceding_word_lower(text, pos).as_str(),
        "in" | "since"
            | "from"
            | "until"
            | "by"
            | "circa"
            | "year"
            | "born"
            | "died"
            | "around"
            | "after"
            | "before"
            | "during"
            | "of"
    )
}

fn parse_roman(word: &str) -> Option<u64> {
    if word.is_empty()
        || word.len() > 12
        || !word
            .bytes()
            .all(|b| matches!(b, b'I' | b'V' | b'X' | b'L' | b'C'))
    {
        return None;
    }
    let val = |b: u8| match b {
        b'I' => 1u64,
        b'V' => 5,
        b'X' => 10,
        b'L' => 50,
        b'C' => 100,
        _ => 0,
    };
    let bytes = word.as_bytes();
    let mut total = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        let cur = val(bytes[i]);
        let next = bytes.get(i + 1).copied().map(val).unwrap_or(0);
        if cur < next {
            total += next - cur;
            i += 2;
        } else {
            total += cur;
            i += 1;
        }
    }
    if !(1..=399).contains(&total) {
        return None;
    }
    // Canonical Roman round-trip check rejects malformed sequences like "IIV" or "VV".
    if to_canonical_roman(total) == word {
        Some(total)
    } else {
        None
    }
}

fn to_canonical_roman(mut n: u64) -> String {
    const TABLE: &[(u64, &str)] = &[
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

fn roman_in_context(text: &str, pos: usize, word: &str, french: bool) -> Option<String> {
    let n = parse_roman(word)?;
    let prev = preceding_word_lower(text, pos);
    let is_structural = matches!(
        prev.as_str(),
        "chapter"
            | "chapitre"
            | "part"
            | "partie"
            | "book"
            | "livre"
            | "act"
            | "acte"
            | "scene"
            | "scène"
            | "volume"
            | "tome"
            | "section"
            | "war"
            | "mondiale"
    );
    if is_structural {
        return Some(integer(n, french));
    }
    let is_regnal = matches!(
        prev.as_str(),
        "louis"
            | "henry"
            | "henri"
            | "charles"
            | "edward"
            | "édouard"
            | "george"
            | "georges"
            | "richard"
            | "philip"
            | "philippe"
            | "napoleon"
            | "napoléon"
            | "françois"
            | "francis"
            | "elizabeth"
            | "élisabeth"
            | "pope"
            | "pape"
            | "king"
            | "roi"
            | "queen"
            | "reine"
    );
    if is_regnal {
        if french {
            return Some(if n == 1 {
                "premier".into()
            } else {
                integer(n, true)
            });
        }
        return Some(format!("the {}", en_ordinal(n)?));
    }
    None
}

fn grouped_integer(text: &str, comma_groups: bool) -> Option<String> {
    let groups: Vec<_> = text
        .split(|c: char| c.is_whitespace() || (comma_groups && c == ','))
        .collect();
    if groups
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    if groups.len() > 1 && (groups[0].len() > 3 || groups[1..].iter().any(|part| part.len() != 3)) {
        return None;
    }
    let digits = groups.concat();
    if digits.len() > 1 && digits.starts_with('0') {
        None
    } else {
        Some(digits)
    }
}

fn number(text: &str, french: bool) -> Option<String> {
    let (sign, mut body) = match text.chars().next()? {
        '-' | '−' => (
            if french { "moins " } else { "minus " },
            &text[text.chars().next()?.len_utf8()..],
        ),
        '+' => ("plus ", &text[1..]),
        _ => ("", text),
    };
    let percent = body.ends_with('%');
    if percent {
        body = body[..body.len() - 1].trim_end();
    }
    let decimal = if french && body.contains(',') {
        ','
    } else {
        '.'
    };
    if body.matches(decimal).count() > 1 || (french && body.contains(',') && body.contains('.')) {
        return None;
    }
    let (whole, fraction) = match body.split_once(decimal) {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (body, None),
    };
    let digits = grouped_integer(whole, !french)?;
    let n: u64 = digits.parse().ok()?;
    let mut spoken = format!("{sign}{}", integer(n, french));
    if let Some(fraction) = fraction {
        if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if french && decimal == '.' && fraction.len() == 3 && n != 0 {
            return None;
        }
        spoken.push_str(if french { " virgule " } else { " point " });
        spoken.push_str(
            &fraction
                .bytes()
                .map(|b| integer(u64::from(b - b'0'), french))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if percent {
        spoken.push_str(if french { " pour cent" } else { " percent" });
    }
    Some(spoken)
}

fn format_currency(symbol: char, amount: &str, french: bool) -> Option<String> {
    let decimal = if french && amount.contains(',') {
        ','
    } else if !french && amount.contains('.') {
        '.'
    } else if amount.contains(',') && !amount.contains('.') {
        ','
    } else {
        '.'
    };
    if amount.matches(decimal).count() > 1 {
        return None;
    }
    let (whole_s, cents_s) = match amount.split_once(decimal) {
        Some((w, c)) => (w, Some(c)),
        None => (amount, None),
    };
    let whole_digits = grouped_integer(whole_s, decimal == '.')?;
    let whole: u64 = whole_digits.parse().ok()?;
    if whole > 1_000_000_000_000 {
        return None;
    }
    let cents: Option<u64> = match cents_s {
        None => None,
        Some(c) if c.len() == 2 && c.bytes().all(|b| b.is_ascii_digit()) => Some(c.parse().ok()?),
        Some(_) => return None,
    };

    let (unit_sg, unit_pl, sub_sg, sub_pl) = match (symbol, french) {
        ('$', false) => ("dollar", "dollars", "cent", "cents"),
        ('$', true) => ("dollar", "dollars", "cent", "cents"),
        ('€', false) => ("euro", "euros", "cent", "cents"),
        ('€', true) => ("euro", "euros", "centime", "centimes"),
        ('£', false) => ("pound", "pounds", "penny", "pence"),
        ('£', true) => ("livre", "livres", "penny", "pence"),
        _ => return None,
    };
    let unit = if whole == 1 { unit_sg } else { unit_pl };
    let whole_words = integer(whole, french);
    match cents {
        None | Some(0) => Some(format!("{whole_words} {unit}")),
        Some(c) if french => Some(format!("{whole_words} {unit} {}", integer(c, true))),
        Some(c) => {
            let sub = if c == 1 { sub_sg } else { sub_pl };
            Some(format!(
                "{whole_words} {unit} and {} {sub}",
                integer(c, false)
            ))
        }
    }
}

fn try_prefix_currency(text: &str, pos: usize, french: bool) -> Option<(usize, String)> {
    let sym = text[pos..].chars().next()?;
    if !matches!(sym, '$' | '€' | '£') {
        return None;
    }
    let after_sym = pos + sym.len_utf8();
    let ws = space_run(text, after_sym);
    let num_start = after_sym + ws;
    if !text[num_start..].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let end = numeric_end(text, num_start);
    let amount = &text[num_start..end];
    if amount.ends_with('%') {
        return None;
    }
    // Reject if followed directly by letters (e.g. "$10x") or slash/dash.
    if text[end..].starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '-' | '–')) {
        return None;
    }
    let spoken = format_currency(sym, amount, french)?;
    Some((end, spoken))
}

fn try_ordinal(text: &str, pos: usize, french: bool) -> Option<(usize, String)> {
    let digit_end = text[pos..].bytes().take_while(u8::is_ascii_digit).count() + pos;
    if digit_end == pos || digit_end - pos > 4 {
        return None;
    }
    let digits = &text[pos..digit_end];
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    let rest = &text[digit_end..];
    let suffix_end = rest
        .char_indices()
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map(|(i, c)| digit_end + i + c.len_utf8())?;
    let suffix = &text[digit_end..suffix_end];
    if text[suffix_end..].starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    if !french {
        let expected = match n % 100 {
            11..=13 => "th",
            _ => match n % 10 {
                1 => "st",
                2 => "nd",
                3 => "rd",
                _ => "th",
            },
        };
        if suffix.eq_ignore_ascii_case(expected) {
            return Some((suffix_end, en_ordinal(n)?));
        }
    } else {
        let lower = suffix.to_lowercase();
        let feminine = match (n, lower.as_str()) {
            (1, "er") => false,
            (1, "re" | "ère") => true,
            (2.., "e" | "ème") => false,
            _ => return None,
        };
        return Some((suffix_end, fr_ordinal(n, feminine)?));
    }
    None
}

fn abbreviation(word: &str, french: bool, dot: bool) -> Option<&'static str> {
    match (french, word, dot) {
        (true, "M", true) => Some("monsieur"),
        (true, "Mme", _) => Some("madame"),
        (true, "Mmes", _) => Some("mesdames"),
        (true, "Mlle", _) => Some("mademoiselle"),
        (true, "Mlles", _) => Some("mesdemoiselles"),
        (true, "Dr", _) => Some("docteur"),
        (true, "Pr" | "Prof", _) => Some("professeur"),
        (false, "Mr", _) => Some("Mister"),
        (false, "Mrs", _) => Some("Missus"),
        (false, "Ms", _) => Some("Miz"),
        (false, "Dr", _) => Some("Doctor"),
        (false, "Prof", _) => Some("Professor"),
        (_, "etc", true) => Some("et cetera"),
        _ => None,
    }
}

/// French title before a name in English text ("MM. Debienne", "M. de Chagny", "Mme Giry").
fn french_title(
    text: &str,
    pos: usize,
    word_end: usize,
    word: &str,
    dot: bool,
) -> Option<&'static str> {
    let spoken = match (word, dot) {
        ("MM", true) => "Messieurs",
        ("M", true) => "Monsieur",
        ("Mme", _) => "Madame",
        ("Mmes", _) => "Mesdames",
        ("Mlle", _) => "Mademoiselle",
        ("Mlles", _) => "Mesdemoiselles",
        _ => return None,
    };
    let mut before = text[..pos].trim_end().chars().rev();
    if before.next() == Some('.')
        && before.next().is_some_and(char::is_uppercase)
        && before.next().is_none_or(|c| !c.is_alphabetic())
    {
        return None;
    }
    let after = &text[word_end + usize::from(dot)..];
    let rest = after.trim_start_matches([' ', '\u{a0}', '\u{202f}']);
    if rest.len() == after.len() || !rest.starts_with(char::is_alphabetic) {
        return None;
    }
    let mut words = rest
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty());
    let mut name = words.next()?;
    if matches!(name, "de" | "du" | "des" | "d" | "la" | "le") {
        name = words.next()?;
    }
    let mut letters = name.chars();
    (letters.next().is_some_and(char::is_uppercase) && letters.next().is_some()).then_some(spoken)
}

fn dash_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}')
}

fn space_run(text: &str, from: usize) -> usize {
    text[from..]
        .chars()
        .take_while(|c| dash_space(*c))
        .map(char::len_utf8)
        .sum()
}

fn core_end(text: &str, start: usize) -> usize {
    text[start..]
        .char_indices()
        .take_while(|(_, c)| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '.' | ','
                        | '/'
                        | ':'
                        | '-'
                        | '−'
                        | '–'
                        | '—'
                        | '_'
                        | '+'
                        | '%'
                        | '€'
                        | '$'
                        | '£'
                        | '\u{200b}'
                        | '\u{feff}'
                        | '\u{ad}'
                )
        })
        .last()
        .map_or(start, |(i, c)| start + i + c.len_utf8())
}

fn numeric_end(text: &str, start: usize) -> usize {
    let mut end = core_end(text, start);
    loop {
        let gap_end = text[end..]
            .char_indices()
            .take_while(|(_, c)| c.is_whitespace())
            .last()
            .map_or(end, |(i, c)| end + i + c.len_utf8());
        if gap_end == end {
            break;
        }
        let next_end = core_end(text, gap_end);
        if next_end == gap_end {
            break;
        }
        let next = &text[gap_end..next_end];
        let head_digits = next.bytes().take_while(u8::is_ascii_digit).count();
        let prefix = text[start..end].trim_start_matches(['-', '+', '−']);
        let first_digits = prefix.bytes().take_while(u8::is_ascii_digit).count();
        let group_gap = text[end..gap_end]
            .chars()
            .all(|c| matches!(c, ' ' | '\u{a0}' | '\u{202f}'));
        let following_digit = text[next_end..]
            .trim_start()
            .starts_with(|c: char| c.is_ascii_digit());
        if next == "%"
            || (group_gap
                && first_digits <= 3
                && head_digits == 3
                && next
                    .trim_end_matches('%')
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, ',' | '.')))
            || next.starts_with(['/', ':'])
            || (matches!(next, "." | "-" | "–" | "−" | "—") && following_digit)
            || (head_digits > 0
                && (prefix.ends_with(['/', ':', '.', '-', '–', '−', '—'])
                    || prefix.starts_with('0')
                    || text[start..end].starts_with('+')))
        {
            end = next_end;
        } else {
            break;
        }
    }
    while end > start && text[..end].ends_with(['.', ',']) {
        end -= 1;
    }
    end
}

fn previous_identifier(text: &str, start: usize) -> bool {
    let before = text[..start].trim_end();
    if before.ends_with(['#', '$', '€', '£']) {
        return true;
    }
    matches!(
        before
            .split_whitespace()
            .next_back()
            .unwrap_or("")
            .trim_end_matches(':')
            .to_lowercase()
            .as_str(),
        "id" | "isbn"
            | "issn"
            | "ref"
            | "réf"
            | "reference"
            | "référence"
            | "code"
            | "tel"
            | "tél"
            | "téléphone"
            | "phone"
            | "version"
    )
}

fn language_matches(entry_lang: &str, utterance_lang: &str) -> bool {
    let a = entry_lang.split('-').next().unwrap_or(entry_lang);
    let b = utterance_lang.split('-').next().unwrap_or(utterance_lang);
    entry_lang.eq_ignore_ascii_case(utterance_lang) || a.eq_ignore_ascii_case(b)
}

fn matches_word_boundary(text: &str, start: usize, end: usize) -> bool {
    let seg = &text[start..end];
    let starts_alnum = seg.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = seg.chars().next_back().is_some_and(char::is_alphanumeric);
    let before_ok = !starts_alnum
        || text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
    let after_ok = !ends_alnum
        || text[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
    before_ok && after_ok
}

fn match_pronunciation<'a>(
    entries: &'a [PronunciationEntry],
    text: &str,
    pos: usize,
    base: usize,
    language: &str,
) -> Option<&'a PronunciationEntry> {
    let mut best: Option<(u8, usize, &'a PronunciationEntry)> = None;
    for entry in entries {
        if entry.written.is_empty() || !language_matches(&entry.language, language) {
            continue;
        }
        if !text[pos..].starts_with(&entry.written) {
            continue;
        }
        let end = pos + entry.written.len();
        match entry.scope {
            PronunciationScope::Anchor => {
                let Some(anchor) = &entry.anchor else {
                    continue;
                };
                let exact_range = anchor.range.start as usize == base + pos
                    && anchor.range.end as usize == base + end;
                let quote_ctx = anchor.quote == entry.written
                    && (!anchor.prefix.is_empty() || !anchor.suffix.is_empty())
                    && text[..pos].ends_with(&anchor.prefix)
                    && text[end..].starts_with(&anchor.suffix);
                if exact_range || quote_ctx {
                    let cand = (2u8, entry.written.len(), entry);
                    if best.is_none_or(|b| (cand.0, cand.1) > (b.0, b.1)) {
                        best = Some(cand);
                    }
                }
            }
            PronunciationScope::Book => {
                if matches_word_boundary(text, pos, end) {
                    let cand = (1u8, entry.written.len(), entry);
                    if best.is_none_or(|b| (cand.0, cand.1) > (b.0, b.1)) {
                        best = Some(cand);
                    }
                }
            }
        }
    }
    best.map(|(_, _, e)| e)
}

impl Realization {
    fn append(
        &mut self,
        source: &str,
        start: usize,
        end: usize,
        base: usize,
        replacement: Option<&str>,
        engine: &str,
    ) -> Result<(), WireError> {
        let engine_start = self.text.len();
        if let Some(replacement) = replacement {
            self.text.push_str(replacement);
            self.segments.push(json!({
                "reading_range": { "start": base + start, "end": base + end },
                "engine_range": { "start": engine_start, "end": self.text.len() }
            }));
        } else {
            let (normalized, segments) =
                normalize_typography(&source[start..end], engine, base + start)?;
            self.text.push_str(&normalized);
            self.segments
                .extend(segments.into_iter().map(|mut segment| {
                    for side in ["start", "end"] {
                        segment["engine_range"][side] = json!(
                            segment["engine_range"][side].as_u64().unwrap() as usize + engine_start
                        );
                    }
                    segment
                }));
        }
        Ok(())
    }

    fn warn(&mut self, code: &str, base: usize, start: usize, end: usize) {
        self.warnings.push(QualityObservation {
            code: code.to_string(),
            severity: QualitySeverity::Warning,
            message: format!(
                "Ambiguous reading token preserved verbatim at UTF-8 reading range {}..{}; an explicit pronunciation or text correction is needed to disambiguate it.",
                base + start,
                base + end
            ),
        });
    }
}

/// Realize `text` under Contracts v2.0 `enfr-reading-v2` with optional `pronunciation_intents`.
pub fn normalize(
    text: &str,
    language: &str,
    base: usize,
    engine: &str,
    pronunciations: &[PronunciationEntry],
) -> Result<Realization, WireError> {
    base.checked_add(text.len()).ok_or_else(|| {
        WireError::invalid_input("reading range exceeds addressable UTF-8 bounds")
    })?;
    let french = match language
        .split('-')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("fr") => true,
        Some("en") => false,
        _ => {
            return Err(WireError::unsupported(
                "reading normalization supports EN/FR only",
            ))
        }
    };

    let mut result = Realization {
        text: String::new(),
        segments: Vec::new(),
        warnings: Vec::new(),
    };

    let mut pos = 0;
    while pos < text.len() {
        // 1. User pronunciation intents take highest priority.
        if let Some(entry) = match_pronunciation(pronunciations, text, pos, base, language) {
            let end = pos + entry.written.len();
            if let Some(spoken) = &entry.spoken {
                result.append(text, pos, end, base, Some(spoken), engine)?;
            } else {
                result.append(text, pos, end, base, None, engine)?;
                if entry.ipa.is_some() {
                    result.warnings.push(QualityObservation {
                        code: "ipa_intent_recorded".into(),
                        severity: QualitySeverity::Info,
                        message: format!(
                            "Pronunciation intent '{}' carries IPA without spoken respelling; recorded in synthesis identity.",
                            entry.intent_id
                        ),
                    });
                }
            }
            pos = end;
            continue;
        }

        let c = text[pos..].chars().next().unwrap();

        // 2. Dialogue dashes: leading turn dash stripped; mid-sentence spaced em-dash paused.
        let after = pos + c.len_utf8();
        if pos == 0 && matches!(c, '—' | '–') && space_run(text, after) > 0 {
            let end = after + space_run(text, after);
            result.append(text, pos, end, base, Some(""), engine)?;
            pos = end;
            continue;
        }
        if pos > 0 && dash_space(c) {
            let run = space_run(text, pos);
            if text[pos + run..].starts_with('—') {
                let tail = pos + run + '—'.len_utf8();
                let trailing = space_run(text, tail);
                if trailing > 0 {
                    let end = tail + trailing;
                    let punctuated = result.text.ends_with([',', ';', ':', '.', '!', '?']);
                    let spoken = if punctuated { " " } else { ", " };
                    result.append(text, pos, end, base, Some(spoken), engine)?;
                    pos = end;
                    continue;
                }
            }
        }

        // 3. Prefix currencies ($25, $12.50, €12,50, £5).
        if matches!(c, '$' | '€' | '£') {
            if let Some((end, spoken)) = try_prefix_currency(text, pos, french) {
                result.append(text, pos, end, base, Some(&spoken), engine)?;
                pos = end;
                continue;
            }
        }

        // 4. Ordinals (1st, 2nd, 21st, 1er, 1re, 2e, 3ème) before general numbers.
        if c.is_ascii_digit() {
            if let Some((end, spoken)) = try_ordinal(text, pos, french) {
                result.append(text, pos, end, base, Some(&spoken), engine)?;
                pos = end;
                continue;
            }
        }

        let next_digit = text[after..].starts_with(|ch: char| ch.is_ascii_digit());
        if c.is_ascii_digit() || (matches!(c, '-' | '+' | '−' | '.' | ',') && next_digit) {
            let end = numeric_end(text, pos);
            let token = &text[pos..end];

            // Check postfix currency symbol (e.g., "12,50 €" or "25 $").
            let ws_after = space_run(text, end);
            let postfix_sym = text[end + ws_after..].chars().next();
            if let Some(sym @ ('€' | '$' | '£')) = postfix_sym {
                if !previous_identifier(text, pos) {
                    if let Some(spoken) = format_currency(sym, token, french) {
                        let total_end = end + ws_after + sym.len_utf8();
                        result.append(text, pos, total_end, base, Some(&spoken), engine)?;
                        pos = total_end;
                        continue;
                    }
                }
            }

            let spoken = if previous_identifier(text, pos) {
                None
            } else if !french
                && token.len() == 4
                && token.bytes().all(|b| b.is_ascii_digit())
                && is_year_context(text, pos)
            {
                token
                    .parse::<u64>()
                    .ok()
                    .and_then(en_year_spoken)
                    .or_else(|| number(token, false))
            } else {
                number(token, french)
            };

            if let Some(spoken) = spoken {
                result.append(text, pos, end, base, Some(&spoken), engine)?;
            } else {
                result.append(text, pos, end, base, Some(token), engine)?;
                result.warn("ambiguous_numeric_text", base, pos, end);
            }
            pos = end;
        } else if c.is_numeric() {
            let end = core_end(text, pos);
            let token = &text[pos..end];
            result.append(text, pos, end, base, Some(token), engine)?;
            result.warn("ambiguous_numeric_text", base, pos, end);
            pos = end;
        } else if c.is_alphabetic() {
            let word_end = text[pos..]
                .char_indices()
                .take_while(|(_, ch)| ch.is_alphabetic())
                .last()
                .map(|(i, ch)| pos + i + ch.len_utf8())
                .unwrap();
            let word = &text[pos..word_end];
            let dot = text[word_end..].starts_with('.');

            // Contextual Roman numerals (e.g. "Chapter IV", "Louis XIV", "Henry VIII").
            if !dot && !text[word_end..].starts_with(|ch: char| ch.is_ascii_digit() || ch == '_') {
                if let Some(spoken) = roman_in_context(text, pos, word, french) {
                    result.append(text, pos, word_end, base, Some(&spoken), engine)?;
                    pos = word_end;
                    continue;
                }
            }

            let title = if !french {
                french_title(text, pos, word_end, word, dot)
            } else {
                None
            };
            if let Some(spoken) = title
                .or_else(|| abbreviation(word, french, dot))
                .filter(|_| {
                    !text[word_end..].starts_with(|ch: char| ch.is_ascii_digit() || ch == '_')
                })
            {
                let end = word_end + usize::from(dot);
                result.append(text, pos, end, base, Some(spoken), engine)?;
                pos = end;
            } else {
                let end = core_end(text, pos);
                let token = &text[pos..end];
                if token.chars().any(|ch| ch.is_numeric()) {
                    result.append(text, pos, end, base, Some(token), engine)?;
                    result.warn("ambiguous_numeric_text", base, pos, end);
                } else {
                    result.append(text, pos, word_end, base, None, engine)?;
                    if dot && matches!(word, "St" | "p" | "pp" | "av" | "No") {
                        result.warn("ambiguous_abbreviation", base, pos, word_end + 1);
                    }
                    pos = word_end;
                    continue;
                }
                pos = end;
            }
        } else {
            result.append(text, pos, after, base, None, engine)?;
            pos = after;
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn realize(text: &str, language: &str) -> Realization {
        normalize(text, language, 9, "supertonic3", &[]).unwrap()
    }

    fn assert_contiguous(source: &str, base: usize, r: &Realization) {
        let mut reading_end = base;
        let mut engine_end = 0;
        for seg in &r.segments {
            let rs = seg["reading_range"]["start"].as_u64().unwrap() as usize;
            let re = seg["reading_range"]["end"].as_u64().unwrap() as usize;
            let es = seg["engine_range"]["start"].as_u64().unwrap() as usize;
            let ee = seg["engine_range"]["end"].as_u64().unwrap() as usize;
            assert_eq!(rs, reading_end);
            assert_eq!(es, engine_end);
            assert!(source.get(rs - base..re - base).is_some());
            assert!(r.text.get(es..ee).is_some());
            reading_end = re;
            engine_end = ee;
        }
        assert_eq!(reading_end, base + source.len());
        assert_eq!(engine_end, r.text.len());
    }

    #[test]
    fn combines_dialogue_dashes_and_french_titles_in_english() {
        let r = realize("— MM. Debienne — and M. de Chagny — left.", "en");
        assert_eq!(r.text, "Messieurs Debienne, and Monsieur de Chagny, left.");
        assert_contiguous("— MM. Debienne — and M. de Chagny — left.", 9, &r);
    }

    #[test]
    fn expands_currencies_ordinals_years_and_roman_numerals() {
        assert_eq!(
            realize("In 1984, Chapter IV cost $12.50 on the 21st.", "en").text,
            "In nineteen eighty-four, Chapter four cost twelve dollars and fifty cents on the twenty-first."
        );
        assert_eq!(
            realize("Henry VIII met Louis XIV in 1905.", "en").text,
            "Henry the eighth met Louis the fourteenth in nineteen oh-five."
        );
        assert_eq!(
            realize("Chapitre IX : Louis XIV paya 12,50 € le 1er mai et le 2e jour.", "fr").text,
            "Chapitre neuf : Louis quatorze paya douze euros cinquante le premier mai et le deuxième jour."
        );
        assert_eq!(realize("€12,50", "fr").text, "douze euros cinquante");
        assert_eq!(realize("£5", "en").text, "five pounds");
        // Pronoun "I" is never touched as a Roman numeral.
        assert_eq!(
            realize("I saw 1984 pages.", "en").text,
            "I saw one thousand nine hundred eighty-four pages."
        );
    }

    #[test]
    fn applies_book_and_anchor_pronunciation_intents_preserving_contiguous_maps() {
        let entries = vec![
            PronunciationEntry {
                intent_id: "p1".into(),
                written: "Aethelred".into(),
                spoken: Some("Eth-ul-red".into()),
                ipa: None,
                language: "en".into(),
                scope: PronunciationScope::Book,
                anchor: None,
            },
            PronunciationEntry {
                intent_id: "p2".into(),
                written: "lead".into(),
                spoken: Some("led".into()),
                ipa: None,
                language: "en".into(),
                scope: PronunciationScope::Anchor,
                anchor: Some(Anchor {
                    source_snapshot: whisperbook_wire::ArtifactRef {
                        schema_id: "whisperbook.source_snapshot".into(),
                        schema_version: 2,
                        sha256: "a".repeat(64),
                        media_type: "text/plain".into(),
                        byte_length: 100,
                    },
                    range: whisperbook_wire::ByteRange { start: 0, end: 4 },
                    quote: "lead".into(),
                    prefix: "heavy ".into(),
                    suffix: " weight".into(),
                }),
            },
        ];
        let src = "Aethelred carried a heavy lead weight to lead the way.";
        let r = normalize(src, "en", 12, "supertonic3", &entries).unwrap();
        assert_eq!(
            r.text,
            "Eth-ul-red carried a heavy led weight to lead the way."
        );
        assert_contiguous(src, 12, &r);
    }

    #[test]
    fn french_and_english_cardinals_and_ambiguous_tokens_remain_exact() {
        assert_eq!(
            realize("12\u{202f}400", "fr").text,
            "douze mille quatre cents"
        );
        assert_eq!(
            realize("-12.50%", "en").text,
            "minus twelve point five zero percent"
        );
        for ambiguous in ["2026-11-14", "12:30", "AB123", "007", "10–12", "ID 1234"] {
            let r = realize(ambiguous, "fr");
            assert_eq!(r.text, ambiguous);
            assert!(!r.warnings.is_empty(), "{ambiguous}");
        }
    }
}
