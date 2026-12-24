//! The parts of a search term: its words, and the kinds of files and times they can name.

use jiff::civil::Date;
use jiff::{Zoned, tz::TimeZone};
use std::time::{Duration, SystemTime};

/// Extensions of the files `document:`, `archive:` and `code:` stand for. MIME types do not
/// tell these apart.
const KINDS: &[(&str, &[&str])] = &[
    (
        "document",
        &[
            "pdf", "epub", "fb2", "mobi", "azw3", "djvu", "doc", "docx", "docm", "xls", "xlsx",
            "xlsm", "ppt", "pptx", "pptm", "odt", "ods", "odp", "rtf", "txt", "md", "tex", "csv",
            "html", "htm", "ps",
        ],
    ),
    (
        "archive",
        &[
            "zip", "7z", "rar", "tar", "tgz", "tbz2", "txz", "tzst", "gz", "bz2", "xz", "zst",
            "lz4", "lzma", "cab", "iso", "deb", "rpm", "jar",
        ],
    ),
    (
        "code",
        &[
            "rs", "c", "h", "cc", "cpp", "cxx", "hpp", "cs", "go", "java", "kt", "kts", "swift",
            "py", "rb", "pl", "php", "lua", "js", "mjs", "jsx", "ts", "tsx", "vue", "css", "scss",
            "html", "sh", "bash", "fish", "sql", "json", "yaml", "yml", "toml", "xml", "ron",
            "zig", "hs", "ml", "ex", "exs", "clj", "scala", "dart", "nix", "cmake",
        ],
    ),
];

/// The extensions that the kind of files `name` stands for.
pub(super) fn kind_extensions(name: &str) -> Option<&'static [&'static str]> {
    KINDS
        .iter()
        .find(|(kind, _)| *kind == name)
        .map(|(_, extensions)| *extensions)
}

/// Splits a search term into words at whitespace. A quote at the start of a word, or of the
/// value in `filter:"…"`, makes one word up to the closing quote, or to the end of the term.
pub(super) fn split_words(term: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = term.trim_start();
    while !rest.is_empty() {
        let end = match quote_start(rest) {
            Some(open) => rest[open + 1..]
                .find('"')
                .map_or(rest.len(), |length| open + length + 2),
            None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
        };
        words.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    words
}

/// Where the quote opens in the word that `rest` starts with.
fn quote_start(rest: &str) -> Option<usize> {
    let open = rest.find('"')?;
    let before = rest[..open].strip_prefix('-').unwrap_or(&rest[..open]);
    let is_filter = before
        .strip_suffix(':')
        .is_some_and(|filter| filter.bytes().all(|byte| byte.is_ascii_alphabetic()));
    (before.is_empty() || is_filter).then_some(open)
}

/// `value` without the quotes around it; the closing one may not be typed yet.
pub(super) fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .map_or(value, |quoted| quoted.strip_suffix('"').unwrap_or(quoted))
}

/// The times from `from` until just before `until`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct TimeRange {
    from: Option<SystemTime>,
    until: Option<SystemTime>,
}

impl TimeRange {
    /// Parses what follows `modified` or `created`: `<6h` is less than 6 hours ago and `>30d`
    /// longer ago than 30 days, while a day, month or year such as `2026-12-01`, `2026-12`,
    /// `today` or `yesterday` is compared as a date, or matched as a whole after `:`.
    pub(super) fn parse(text: &str, now: &Zoned) -> Option<Self> {
        let (operator, value) = [">=", "<=", ">", "<", ":", "="]
            .into_iter()
            .find_map(|operator| Some((operator, text.strip_prefix(operator)?)))?;
        if let Some(age) = parse_age(value) {
            let then = SystemTime::from(now.timestamp()).checked_sub(age)?;
            return Some(match operator {
                ">" | ">=" => Self {
                    from: None,
                    until: Some(then),
                },
                _ => Self {
                    from: Some(then),
                    until: None,
                },
            });
        }
        let (first, next) = parse_dates(value, now.date())?;
        let start_of = |date: Date| {
            let start = date.to_zoned(TimeZone::clone(now.time_zone())).ok()?;
            Some(SystemTime::from(start.timestamp()))
        };
        let (start, end) = (start_of(first)?, start_of(next)?);
        let (from, until) = match operator {
            ">=" => (Some(start), None),
            ">" => (Some(end), None),
            "<" => (None, Some(start)),
            "<=" => (None, Some(end)),
            _ => (Some(start), Some(end)),
        };
        Some(Self { from, until })
    }

    /// The times in both ranges.
    pub(super) fn and(self, other: Self) -> Self {
        Self {
            from: self.from.max(other.from),
            until: match (self.until, other.until) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }

    pub(super) fn contains(&self, time: SystemTime) -> bool {
        self.from.is_none_or(|from| time >= from) && self.until.is_none_or(|until| time < until)
    }
}

/// Parses an age such as `30m`, `6h`, `2d`, `3w` or `1y`.
fn parse_age(value: &str) -> Option<Duration> {
    const HOUR: u64 = 60 * 60;
    const DAY: u64 = 24 * HOUR;
    let split = value.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = value.split_at(split);
    let seconds = match unit {
        "m" | "min" => 60,
        "h" => HOUR,
        "d" => DAY,
        "w" => 7 * DAY,
        "y" => 365 * DAY,
        _ => return None,
    };
    number
        .parse::<u64>()
        .ok()?
        .checked_mul(seconds)
        .map(Duration::from_secs)
}

/// The first day of the day, month or year `value`, and the day after it ends.
fn parse_dates(value: &str, today: Date) -> Option<(Date, Date)> {
    match value {
        "today" => return Some((today, today.tomorrow().ok()?)),
        "yesterday" => return Some((today.yesterday().ok()?, today)),
        _ => {}
    }
    let mut parts = value.split('-');
    let mut part = |length: usize| match parts.next() {
        None => Some(None),
        Some(text) if text.len() == length && text.bytes().all(|b| b.is_ascii_digit()) => {
            text.parse::<i16>().ok().map(Some)
        }
        Some(_) => None,
    };
    let (year, month, day) = (part(4)??, part(2)?, part(2)?);
    if parts.next().is_some() {
        return None;
    }
    let first = Date::new(
        year,
        i8::try_from(month.unwrap_or(1)).ok()?,
        i8::try_from(day.unwrap_or(1)).ok()?,
    )
    .ok()?;
    let next = match (month, day) {
        (_, Some(_)) => first.tomorrow().ok()?,
        (Some(_), None) => first.last_of_month().tomorrow().ok()?,
        (None, _) => first.last_of_year().tomorrow().ok()?,
    };
    Some((first, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Zoned {
        "2026-12-24T15:30:00-08:00[America/Los_Angeles]"
            .parse()
            .unwrap()
    }

    fn at(time: &str) -> SystemTime {
        let zoned: Zoned = format!("{time}[America/Los_Angeles]").parse().unwrap();
        zoned.timestamp().into()
    }

    #[test]
    fn quotes_keep_words_together() {
        assert_eq!(
            split_words(r#" a "b c" -"d e" in:"f g" -in:"h i" 5"x y" content:"open end"#),
            [
                "a",
                r#""b c""#,
                r#"-"d e""#,
                r#"in:"f g""#,
                r#"-in:"h i""#,
                r#"5"x"#,
                r#"y""#,
                r#"content:"open end"#
            ]
        );
        assert_eq!(split_words("\"é ü"), ["\"é ü"]);
        assert_eq!(unquote("\"b c\""), "b c");
        assert_eq!(unquote("\"b"), "b");
        assert_eq!(unquote("b\""), "b\"");
    }

    #[test]
    fn ages_count_back_from_now() {
        let recent = TimeRange::parse("<6h", &now()).unwrap();
        assert!(recent.contains(at("2026-12-24T09:30:00")));
        assert!(!recent.contains(at("2026-12-24T09:29:59")));
        assert_eq!(TimeRange::parse(":6h", &now()), Some(recent));

        let old = TimeRange::parse(">30d", &now()).unwrap();
        assert!(old.contains(at("2026-11-24T15:29:59")));
        assert!(!old.contains(at("2026-11-24T15:30:00")));

        let between = recent.and(TimeRange::parse(">1h", &now()).unwrap());
        assert!(between.contains(at("2026-12-24T12:00:00")));
        assert!(!between.contains(at("2026-12-24T15:00:00")));
    }

    #[test]
    fn dates_are_whole_local_days_months_and_years() {
        let inside = |text: &str, time: &str| {
            TimeRange::parse(text, &now())
                .unwrap_or_else(|| panic!("{text}"))
                .contains(at(time))
        };
        assert!(inside(":today", "2026-12-24T00:00:00"));
        assert!(!inside(":today", "2026-12-23T23:59:59"));
        assert!(inside(":yesterday", "2026-12-23T23:59:59"));
        assert!(!inside(":yesterday", "2026-12-24T00:00:00"));
        assert!(inside(">=2026-12-01", "2026-12-01T00:00:00"));
        assert!(!inside(">2026-12-01", "2026-12-01T23:59:59"));
        assert!(!inside("<2026-12-01", "2026-12-01T00:00:00"));
        assert!(inside("<=2026-12-01", "2026-12-01T23:59:59"));
        assert!(inside(":2026-02", "2026-02-28T23:59:59"));
        assert!(!inside(":2026-02", "2026-03-01T00:00:00"));
        assert!(inside(":2025", "2025-12-31T23:59:59"));
        assert!(!inside(":2025", "2026-01-01T00:00:00"));
    }

    #[test]
    fn other_texts_are_no_times() {
        for text in [
            "",
            "<",
            "<6",
            "<h",
            "<6x",
            "6h",
            "<-6h",
            ":2026-13",
            ":2026-02-30",
            ":26-01-01",
            ":2026-1-1",
            ":2026-01-01-01",
            ":soon",
            "<99999999999999999999y",
        ] {
            assert_eq!(TimeRange::parse(text, &now()), None, "{text:?}");
        }
    }
}
