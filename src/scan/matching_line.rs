//! The line of a file that shows why a search found it.

use std::ops::Range;

/// Characters shown before the found text, few enough that it stays in view.
const CHARS_BEFORE: usize = 30;
/// Characters shown after it.
const CHARS_AFTER: usize = 200;
/// Bytes that the longest text shown before a match may take.
pub(super) const BYTES_BEFORE: usize = 4 * (CHARS_BEFORE + 1);
/// The same after a match.
pub(super) const BYTES_AFTER: usize = 4 * (CHARS_AFTER + 1);

/// The found text with what surrounds it on its line, all with single spaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchingLine {
    pub before: String,
    pub found: String,
    pub after: String,
}

impl MatchingLine {
    /// The line around `found` in `text`, shortened at both ends.
    pub(super) fn new(text: &[u8], found: Range<usize>) -> Self {
        let is_end = |byte: &u8| matches!(byte, b'\n' | b'\r' | b'\x0c');
        let before = &text[..found.start];
        let before = &before[before.iter().rposition(is_end).map_or(0, |end| end + 1)..];
        let before = tidy(before);
        let cut = before.chars().count().saturating_sub(CHARS_BEFORE);
        let before = if cut == 0 {
            before.trim_start().to_string()
        } else {
            let shown: String = before.chars().skip(cut).collect();
            // Begin with a whole word, unless there is only a part of one
            let start = shown.trim_end().find(' ').map_or(0, |space| space + 1);
            format!("…{}", &shown[start..])
        };

        let after = &text[found.end..];
        let after = tidy(&after[..after.iter().position(is_end).unwrap_or(after.len())]);
        let after = if after.chars().count() > CHARS_AFTER {
            let shown: String = after.chars().take(CHARS_AFTER).collect();
            format!("{shown}…")
        } else {
            after.trim_end().to_string()
        };
        Self {
            before,
            found: tidy(&text[found]),
            after,
        }
    }
}

/// `text` with one space for any white space and control characters.
fn tidy(text: &[u8]) -> String {
    let mut tidy = String::new();
    for c in String::from_utf8_lossy(text).chars() {
        // Where the text was read in parts, it can begin or end within a character
        if c == char::REPLACEMENT_CHARACTER {
            continue;
        }
        if !c.is_whitespace() && !c.is_control() {
            tidy.push(c);
        } else if !tidy.ends_with(' ') {
            tidy.push(' ');
        }
    }
    tidy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, found: &str) -> [String; 3] {
        let start = text.find(found).unwrap();
        let line = MatchingLine::new(text.as_bytes(), start..start + found.len());
        [line.before, line.found, line.after]
    }

    #[test]
    fn a_line_is_shown_without_its_neighbours() {
        assert_eq!(
            line("first\n\tthe  budget for\t2027 \nlast", "budget"),
            ["the ", "budget", " for 2027"]
        );
        assert_eq!(
            line("a quarterly\n  budget, b", "quarterly\n  budget"),
            ["a ", "quarterly budget", ", b"]
        );
        assert_eq!(line("budget", "budget"), ["", "budget", ""]);
    }

    #[test]
    fn a_long_line_is_shortened_around_the_match() {
        let text = format!("{}budget{}", "wörd ".repeat(50), " after".repeat(100));
        let [before, found, after] = line(&text, "budget");
        assert!(before.starts_with("…wörd wörd") && before.ends_with("wörd "));
        assert!(before.chars().count() <= CHARS_BEFORE + 1);
        assert_eq!(found, "budget");
        assert!(after.starts_with(" after") && after.ends_with('…'));
        assert_eq!(after.chars().count(), CHARS_AFTER + 1);

        let [before, ..] = line(&format!("{}budget", "x".repeat(500)), "budget");
        assert_eq!(before, format!("…{}", "x".repeat(CHARS_BEFORE)));
    }

    #[test]
    fn a_character_cut_in_two_is_left_out() {
        let text = "é budget é".as_bytes();
        let line = MatchingLine::new(&text[1..text.len() - 1], 2..8);
        assert_eq!([line.before, line.after], ["", ""]);
    }
}
