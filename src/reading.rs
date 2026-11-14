//! Opt-in, locale-aware intended reading text. These ranges describe submitted
//! text, never observed speech or proportional alignment of digits to samples.
use super::*;

pub const PROFILE: &str = "enfr-reading-v1";
/// Adds dialogue-dash handling; v1 output stays byte-for-byte unchanged.
pub const PROFILE_V2: &str = "enfr-reading-v2";
/// Every accepted `text_normalization` value; the first is the default. `describe` and
/// request validation both read this list.
pub const POLICIES: [&str; 2] = [PROFILE, PROFILE_V2];
pub struct Realization {
    pub text: String,
    pub segments: Vec<Value>,
    pub warnings: Vec<Value>,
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
        // A French period followed by exactly three digits can also mean a
        // borrowed thousands separator. Avoid deciding between 12.400 meanings.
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
            .last()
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
impl Realization {
    fn append(
        &mut self,
        source: &str,
        start: usize,
        end: usize,
        base: usize,
        replacement: Option<&str>,
        engine: &str,
    ) -> Result<()> {
        let engine_start = self.text.len();
        if let Some(replacement) = replacement {
            self.text.push_str(replacement);
            self.segments.push(json!({"reading_range":{"start":base+start,"end":base+end},"engine_range":{"start":engine_start,"end":self.text.len()}}));
        } else {
            let (normalized, segments) =
                normalize_revision(&source[start..end], engine, base + start, false)?;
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
        self.warnings.push(json!({"code":code,"severity":"warning","message":format!("Ambiguous reading token preserved verbatim at UTF-8 reading range {}..{}; an explicit pronunciation or text correction is needed to disambiguate it.",base+start,base+end)}));
    }
}
pub fn normalize(text: &str, language: &str, base: usize, engine: &str) -> Result<Realization> {
    normalize_policy(text, language, base, engine, PROFILE)
}
fn dash_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}')
}
/// Byte length of the whitespace run starting at `from`.
fn space_run(text: &str, from: usize) -> usize {
    text[from..]
        .chars()
        .take_while(|c| dash_space(*c))
        .map(char::len_utf8)
        .sum()
}
/// Realizes `text` under the named reading policy (`PROFILE` or `PROFILE_V2`).
pub fn normalize_policy(
    text: &str,
    language: &str,
    base: usize,
    engine: &str,
    policy: &str,
) -> Result<Realization> {
    let dashes = policy == PROFILE_V2;
    base.checked_add(text.len()).ok_or_else(|| {
        err(
            "invalid_range",
            "Reading range exceeds addressable UTF-8 bounds",
        )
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
            return Err(err(
                "unsupported_language",
                "Reading normalization supports EN/FR only",
            ))
        }
    };
    let mut result = Realization {
        text: String::new(),
        segments: vec![],
        warnings: vec![],
    };
    let mut pos = 0;
    while pos < text.len() {
        let c = text[pos..].chars().next().unwrap();
        if dashes {
            // Leading turn dash: "— " or "– " at the very start of the text.
            let after = pos + c.len_utf8();
            if pos == 0 && matches!(c, '—' | '–') && space_run(text, after) > 0 {
                let end = after + space_run(text, after);
                result.append(text, pos, end, base, Some(""), engine)?;
                pos = end;
                continue;
            }
            // Mid-sentence spaced em dash becomes ", " (a plain space after
            // existing punctuation, so no doubled punctuation is produced).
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
        }
        let next_digit = text[pos + c.len_utf8()..].starts_with(|c: char| c.is_ascii_digit());
        if c.is_ascii_digit() || (matches!(c, '-' | '+' | '−' | '.' | ',') && next_digit) {
            let end = numeric_end(text, pos);
            let token = &text[pos..end];
            let spoken = if previous_identifier(text, pos) {
                None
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
                .take_while(|(_, c)| c.is_alphabetic())
                .last()
                .map(|(i, c)| pos + i + c.len_utf8())
                .unwrap();
            let word = &text[pos..word_end];
            let dot = text[word_end..].starts_with('.');
            if let Some(spoken) = abbreviation(word, french, dot)
                .filter(|_| !text[word_end..].starts_with(|c: char| c.is_ascii_digit() || c == '_'))
            {
                let end = word_end + usize::from(dot);
                result.append(text, pos, end, base, Some(spoken), engine)?;
                pos = end;
            } else {
                let end = core_end(text, pos);
                let token = &text[pos..end];
                if token.chars().any(|c| c.is_numeric()) {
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
            result.append(text, pos, pos + c.len_utf8(), base, None, engine)?;
            pos += c.len_utf8();
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn realize(text: &str, language: &str) -> Realization {
        normalize(text, language, 9, "supertonic3").unwrap()
    }
    #[test]
    fn french_integers_years_and_grouped_thousands_use_french_cardinals() {
        for (source, want) in [
            ("0", "zéro"),
            ("21", "vingt et un"),
            ("71", "soixante et onze"),
            ("80", "quatre-vingts"),
            ("81", "quatre-vingt-un"),
            ("91", "quatre-vingt-onze"),
            ("200", "deux cents"),
            ("201", "deux cent un"),
            ("1000", "mille"),
            ("1001", "mille un"),
            ("12 400", "douze mille quatre cents"),
            ("12\u{202f}400", "douze mille quatre cents"),
            ("12\u{a0}400", "douze mille quatre cents"),
            ("12400", "douze mille quatre cents"),
            ("80 000", "quatre-vingt mille"),
            ("200000", "deux cent mille"),
            ("80000000", "quatre-vingts millions"),
            ("200000000", "deux cents millions"),
            ("2000000000", "deux milliards"),
            ("1972", "mille neuf cent soixante-douze"),
            ("2026", "deux mille vingt-six"),
        ] {
            let r = realize(source, "fr");
            assert_eq!(r.text, want, "{source}");
            assert!(r.warnings.is_empty(), "{source}");
        }
    }
    #[test]
    fn english_integers_and_maximum_u64_are_bounded_and_exact() {
        for (source,want) in [
            ("0","zero"),("21","twenty-one"),("100","one hundred"),("101","one hundred one"),
            ("12,400","twelve thousand four hundred"),("12 400","twelve thousand four hundred"),
            ("2026","two thousand twenty-six"),("1000000","one million"),
            ("18446744073709551615","eighteen quintillion four hundred forty-six quadrillion seven hundred forty-four trillion seventy-three billion seven hundred nine million five hundred fifty-one thousand six hundred fifteen"),
        ] {assert_eq!(realize(source,"en").text,want,"{source}");}
    }
    #[test]
    fn decimal_digits_signs_and_percentages_preserve_precision() {
        for (language, source, want) in [
            ("en", "-12.50%", "minus twelve point five zero percent"),
            (
                "en",
                "+1,234.005 %",
                "plus one thousand two hundred thirty-four point zero zero five percent",
            ),
            ("en", "0.125", "zero point one two five"),
            ("fr", "−12,50 %", "moins douze virgule cinq zéro pour cent"),
            (
                "fr",
                "12 400,05%",
                "douze mille quatre cents virgule zéro cinq pour cent",
            ),
            ("fr", "3.14", "trois virgule un quatre"),
            ("fr", "0.125", "zéro virgule un deux cinq"),
            ("fr", "12,400", "douze virgule quatre zéro zéro"),
        ] {
            let r = realize(source, language);
            assert_eq!(r.text, want, "{source}");
            assert!(r.warnings.is_empty());
        }
    }
    #[test]
    fn ambiguous_dates_identifiers_ranges_and_overflow_are_verbatim_and_flagged() {
        for source in [
            "2026-11-14",
            "14/11/2026",
            "14 / 11 / 2026",
            "14 - 11 - 2026",
            "14.11.2026",
            "12:30",
            "AB123",
            "v1.2.3",
            "Mr2",
            "007",
            "01 23 45 67 89",
            "+33 1 23 45 67 89",
            "10–12",
            "12.400",
            "18446744073709551616",
            ".5",
            "AB\u{200b}123",
            "12\u{200b}400",
            "٠١٢",
        ] {
            let r = realize(source, "fr");
            assert_eq!(r.text, source, "{source}");
            assert!(!r.warnings.is_empty(), "{source}");
        }
        for source in ["ID 1234", "ISBN 978-2-123-45678-9", "€12,50", "code: 1234"] {
            let r = realize(source, "fr");
            assert_eq!(r.text, source, "{source}");
            assert!(!r.warnings.is_empty());
        }
    }
    #[test]
    fn abbreviations_are_locale_specific_and_ambiguous_ones_are_not_guessed() {
        assert_eq!(
            realize("Mr. Bond met Dr. Jones in 2026.", "en").text,
            "Mister Bond met Doctor Jones in two thousand twenty-six."
        );
        assert_eq!(
            realize("Mme. Martin et M. Dupont : 12 400 en 2026.", "fr").text,
            "madame Martin et monsieur Dupont : douze mille quatre cents en deux mille vingt-six."
        );
        let r = realize("St. Paul, p. 12.", "fr");
        assert_eq!(r.text, "St. Paul, p. douze.");
        assert_eq!(r.warnings.len(), 2);
        assert_eq!(realize("12\n400", "fr").text, "douze quatre cents");
        assert_eq!(realize("En 2026 .", "fr").text, "En deux mille vingt-six .");
    }
    #[test]
    fn expansions_have_contiguous_many_to_many_utf8_maps_without_digit_alignment() {
        let source = "« Mme. Martin : 12\u{202f}400,50 % en 2026. »";
        let r = realize(source, "fr-FR");
        let mut reading_end = 9;
        let mut engine_end = 0;
        for segment in &r.segments {
            let range = &segment["reading_range"];
            let engine = &segment["engine_range"];
            let start = range["start"].as_u64().unwrap() as usize;
            let end = range["end"].as_u64().unwrap() as usize;
            let es = engine["start"].as_u64().unwrap() as usize;
            let ee = engine["end"].as_u64().unwrap() as usize;
            assert_eq!(start, reading_end);
            assert_eq!(es, engine_end);
            assert!(source.get(start - 9..end - 9).is_some());
            assert!(r.text.get(es..ee).is_some());
            reading_end = end;
            engine_end = ee;
        }
        assert_eq!(reading_end, 9 + source.len());
        assert_eq!(engine_end, r.text.len());
        let token_start = source.find("12").unwrap();
        let token_end = source.find('%').unwrap() + 1;
        let mapped = r
            .segments
            .iter()
            .find(|s| s["reading_range"]["start"] == 9 + token_start)
            .unwrap();
        assert_eq!(mapped["reading_range"]["end"], 9 + token_end);
        let es = mapped["engine_range"]["start"].as_u64().unwrap() as usize;
        let ee = mapped["engine_range"]["end"].as_u64().unwrap() as usize;
        assert_eq!(
            &r.text[es..ee],
            "douze mille quatre cents virgule cinq zéro pour cent"
        );
    }
    #[test]
    fn turn_dashes_are_v2_only_and_v1_is_unchanged() {
        let src = "— Attends. Je viens — dit-il — tout de suite.";
        for lang in ["fr-FR", "en"] {
            let v1 = normalize(src, lang, 0, "piper-vits").unwrap();
            assert_eq!(v1.text, src);
            let v2 = normalize_policy(src, lang, 0, "piper-vits", PROFILE_V2).unwrap();
            assert_eq!(v2.text, "Attends. Je viens, dit-il, tout de suite.");
            let mut end = 0;
            for segment in &v2.segments {
                assert_eq!(segment["reading_range"]["start"], end);
                end = segment["reading_range"]["end"].as_u64().unwrap();
            }
            assert_eq!(end as usize, src.len());
        }
        let v2 = |t: &str| {
            normalize_policy(t, "en", 0, "piper-vits", PROFILE_V2)
                .unwrap()
                .text
        };
        assert_eq!(v2("\u{2013} Wait."), "Wait.");
        assert_eq!(v2("Yes. \u{2014} No."), "Yes. No.");
        assert_eq!(v2("pages 12 \u{2013} 15"), "pages 12 \u{2013} 15");
        assert_eq!(v2("a\u{2014}b — end \u{2014}"), "a\u{2014}b, end \u{2014}");
    }
}
