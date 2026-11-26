// SPDX-License-Identifier: GPL-3.0-only

//! "Group by" of the list view: which section an item belongs to and the order of the
//! sections. Within a section items keep the order of the sort column.

use std::cmp::{Ordering, Reverse};
use std::time::SystemTime;

use icu::datetime::input::DateTime;
use icu::datetime::{DateTimeFormatter, DateTimeFormatterPreferences, fieldsets};
use icu::locale::Locale;
use jiff::{Timestamp, Zoned};
use jiff_icu::ConvertFrom;
use serde::{Deserialize, Serialize};

use crate::fl;
use crate::item::{Item, ItemMetadata};
use crate::localize::{LANGUAGE_SORTER, LOCALE};

/// What the list view groups by.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum GroupBy {
    #[default]
    None,
    /// Date modified; in Trash, date deleted.
    Modified,
    Kind,
    Size,
}

impl GroupBy {
    /// The choices in menu order.
    pub const ALL: [Self; 4] = [Self::None, Self::Modified, Self::Kind, Self::Size];

    /// Name of the choice in menus; `trash` where the date is the date of deletion.
    pub fn label(self, trash: bool) -> String {
        match self {
            Self::None => fl!("group-by-none"),
            Self::Modified if trash => fl!("group-by-trashed"),
            Self::Modified => fl!("group-by-modified"),
            Self::Kind => fl!("group-by-kind"),
            Self::Size => fl!("group-by-size"),
        }
    }

    /// The section of `item`, `None` when not grouping. `now` carries the local time zone.
    pub fn key(self, item: &Item, now: &Zoned) -> Option<GroupKey> {
        let folder = item.metadata.is_dir();
        Some(match self {
            Self::None => return None,
            Self::Modified => {
                let time = match &item.metadata {
                    ItemMetadata::Trash { entry, .. } => entry.time_deleted,
                    metadata => metadata.modified(),
                };
                GroupKey::Date(date_group(time, now))
            }
            Self::Kind | Self::Size if folder => GroupKey::Folders,
            Self::Kind => GroupKey::Kind(item.type_label()),
            Self::Size => {
                let bytes = match &item.metadata {
                    ItemMetadata::SimpleFile { size } => Some(*size),
                    metadata => metadata.file_size(),
                };
                GroupKey::Size(size_group(bytes))
            }
        })
    }
}

/// Sections by date, declared in the order they are shown: newest first.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DateGroup {
    Today,
    Yesterday,
    Previous7Days,
    Previous30Days,
    /// An earlier month of the current year
    Month(Reverse<i8>),
    /// An earlier year
    Year(Reverse<i16>),
    NoDate,
}

/// The date section of `time` as of `now`, by calendar days in the time zone of `now`, so
/// that days of 23 or 25 hours count as one day. Times in the future count as today.
pub fn date_group(time: Option<SystemTime>, now: &Zoned) -> DateGroup {
    let Some(timestamp) = time.and_then(|time| Timestamp::try_from(time).ok()) else {
        return DateGroup::NoDate;
    };
    let date = timestamp.to_zoned(now.time_zone().clone()).date();
    let today = now.date();
    let Ok(age) = date.until(today) else {
        return DateGroup::NoDate;
    };
    match age.get_days() {
        ..=0 => DateGroup::Today,
        1 => DateGroup::Yesterday,
        2..=7 => DateGroup::Previous7Days,
        8..=30 => DateGroup::Previous30Days,
        _ if date.year() == today.year() => DateGroup::Month(Reverse(date.month())),
        _ => DateGroup::Year(Reverse(date.year())),
    }
}

/// Sections by file size, declared in the order they are shown: largest first. The units
/// are the decimal ones of the Size column, and each lower bound belongs to its section.
/// Folders are not among them; they have a section of their own.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum SizeGroup {
    /// 1 GB or more
    Huge,
    /// 100 MB up to 1 GB
    Large,
    /// 1 MB up to 100 MB
    Medium,
    /// 100 KB up to 1 MB
    Small,
    /// 1 byte up to 100 KB
    Tiny,
    /// 0 bytes
    Empty,
    /// The location does not report a size
    Unknown,
}

pub const fn size_group(bytes: Option<u64>) -> SizeGroup {
    const KB: u64 = 1000;
    const MB: u64 = 1000 * KB;
    const GB: u64 = 1000 * MB;
    const HUGE: u64 = GB;
    const LARGE: u64 = 100 * MB;
    const MEDIUM: u64 = MB;
    const SMALL: u64 = 100 * KB;

    match bytes {
        None => SizeGroup::Unknown,
        Some(0) => SizeGroup::Empty,
        Some(HUGE..) => SizeGroup::Huge,
        Some(LARGE..) => SizeGroup::Large,
        Some(MEDIUM..) => SizeGroup::Medium,
        Some(SMALL..) => SizeGroup::Small,
        Some(_) => SizeGroup::Tiny,
    }
}

/// A section of the grouped list. The order of the keys is the order of the sections.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum GroupKey {
    /// Folders, when grouping by kind or size
    Folders,
    Date(DateGroup),
    /// A kind as shown in the Type column
    Kind(String),
    Size(SizeGroup),
}

impl GroupKey {
    const fn rank(&self) -> u8 {
        match self {
            Self::Folders => 0,
            Self::Date(_) => 1,
            Self::Kind(_) => 2,
            Self::Size(_) => 3,
        }
    }

    /// The name shown in the section header.
    pub fn label(&self) -> String {
        match self {
            Self::Folders => fl!("group-folders"),
            Self::Date(group) => match *group {
                DateGroup::Today => fl!("today"),
                DateGroup::Yesterday => fl!("group-yesterday"),
                DateGroup::Previous7Days => fl!("group-previous-7-days"),
                DateGroup::Previous30Days => fl!("group-previous-30-days"),
                DateGroup::Month(Reverse(month)) => month_name(month, &LOCALE),
                DateGroup::Year(Reverse(year)) => year.to_string(),
                DateGroup::NoDate => fl!("group-no-date"),
            },
            Self::Kind(kind) => kind.clone(),
            Self::Size(group) => match group {
                SizeGroup::Huge => fl!("group-size-huge"),
                SizeGroup::Large => fl!("group-size-large"),
                SizeGroup::Medium => fl!("group-size-medium"),
                SizeGroup::Small => fl!("group-size-small"),
                SizeGroup::Tiny => fl!("group-size-tiny"),
                SizeGroup::Empty => fl!("group-size-empty"),
                SizeGroup::Unknown => fl!("group-size-unknown"),
            },
        }
    }
}

impl Ord for GroupKey {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Date(a), Self::Date(b)) => a.cmp(b),
            (Self::Size(a), Self::Size(b)) => a.cmp(b),
            (Self::Kind(a), Self::Kind(b)) => LANGUAGE_SORTER.compare(a, b).then_with(|| a.cmp(b)),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for GroupKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The name of a month (1 to 12), as dates are written in `locale`.
fn month_name(month: i8, locale: &Locale) -> String {
    let prefs = DateTimeFormatterPreferences::from(locale.clone());
    let formatter = DateTimeFormatter::try_new(prefs, fieldsets::M::long())
        .expect("failed to create DateTimeFormatter");
    let date = jiff::civil::date(2000, month, 1).at(12, 0, 0, 0);
    formatter.format(&DateTime::convert_from(date)).to_string()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use jiff::civil::{DateTime as Civil, date};
    use jiff::tz::TimeZone;

    use super::DateGroup::{Month, NoDate, Previous7Days, Previous30Days, Today, Year, Yesterday};
    use super::*;

    /// New York rules, without depending on the zone database of the system
    const NEW_YORK: &str = "EST5EDT,M3.2.0,M11.1.0";

    fn zoned(zone: &str, at: Civil) -> Zoned {
        at.to_zoned(TimeZone::posix(zone).unwrap()).unwrap()
    }

    fn at(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Civil {
        date(year, month, day).at(hour, minute, 0, 0)
    }

    /// The section of local time `time` when it is local time `now` in `zone`.
    fn group_in(zone: &str, now: Civil, time: Civil) -> DateGroup {
        let time = SystemTime::from(zoned(zone, time).timestamp());
        date_group(Some(time), &zoned(zone, now))
    }

    fn group(now: Civil, time: Civil) -> DateGroup {
        group_in("UTC0", now, time)
    }

    fn month(month: i8) -> DateGroup {
        Month(Reverse(month))
    }

    fn year(year: i16) -> DateGroup {
        Year(Reverse(year))
    }

    #[test]
    fn midnight_separates_today_from_yesterday() {
        let just_after = at(2026, 6, 15, 0, 0);
        assert_eq!(group(just_after, at(2026, 6, 15, 0, 0)), Today);
        assert_eq!(group(just_after, at(2026, 6, 14, 23, 59)), Yesterday);

        let just_before = at(2026, 6, 15, 23, 59);
        assert_eq!(group(just_before, at(2026, 6, 15, 0, 0)), Today);
        assert_eq!(group(just_before, at(2026, 6, 14, 0, 0)), Yesterday);
        assert_eq!(group(just_before, at(2026, 6, 13, 23, 59)), Previous7Days);
    }

    #[test]
    fn previous_days_end_after_the_seventh_and_thirtieth() {
        let now = at(2026, 6, 15, 12, 0);
        for (time, expected) in [
            (at(2026, 6, 8, 0, 0), Previous7Days),
            (at(2026, 6, 7, 23, 59), Previous30Days),
            (at(2026, 5, 16, 0, 0), Previous30Days),
            (at(2026, 5, 15, 23, 59), month(5)),
        ] {
            assert_eq!(group(now, time), expected, "{time}");
        }
    }

    #[test]
    fn month_boundaries() {
        // The previous days reach into the month before
        let now = at(2026, 3, 1, 9, 0);
        assert_eq!(group(now, at(2026, 2, 28, 23, 59)), Yesterday);
        assert_eq!(group(now, at(2026, 2, 22, 0, 0)), Previous7Days);
        assert_eq!(group(now, at(2026, 1, 30, 0, 0)), Previous30Days);
        assert_eq!(group(now, at(2026, 1, 29, 23, 59)), month(1));

        // A leap day is a day like any other
        assert_eq!(
            group(at(2028, 3, 1, 9, 0), at(2028, 2, 29, 9, 0)),
            Yesterday
        );

        let now = at(2026, 11, 30, 9, 0);
        assert_eq!(group(now, at(2026, 10, 31, 0, 0)), Previous30Days);
        assert_eq!(group(now, at(2026, 10, 30, 23, 59)), month(10));
        assert_eq!(group(now, at(2026, 9, 30, 23, 59)), month(9));
        assert_eq!(group(now, at(2026, 1, 1, 0, 0)), month(1));
    }

    #[test]
    fn year_boundaries() {
        let now = at(2027, 1, 1, 0, 30);
        assert_eq!(group(now, at(2026, 12, 31, 23, 59)), Yesterday);
        assert_eq!(group(now, at(2026, 12, 25, 0, 0)), Previous7Days);
        assert_eq!(group(now, at(2026, 12, 2, 0, 0)), Previous30Days);
        assert_eq!(group(now, at(2026, 12, 1, 23, 59)), year(2026));

        let now = at(2026, 6, 15, 12, 0);
        assert_eq!(group(now, at(2026, 1, 1, 0, 0)), month(1));
        assert_eq!(group(now, at(2025, 12, 31, 23, 59)), year(2025));
        assert_eq!(group(now, at(2025, 1, 1, 0, 0)), year(2025));
        assert_eq!(group(now, at(2024, 12, 31, 23, 59)), year(2024));
        assert_eq!(group(now, at(1970, 1, 1, 0, 0)), year(1970));
        assert_eq!(group(now, at(1969, 7, 20, 20, 0)), year(1969));
    }

    #[test]
    fn dst_change_days_count_as_one_day() {
        // Clocks go forward on 8 March 2026: that day has 23 hours
        let now = at(2026, 3, 9, 0, 30);
        assert_eq!(group_in(NEW_YORK, now, at(2026, 3, 8, 0, 0)), Yesterday);
        assert_eq!(
            group_in(NEW_YORK, now, at(2026, 3, 7, 23, 59)),
            Previous7Days
        );
        let now = at(2026, 3, 8, 23, 30);
        assert_eq!(group_in(NEW_YORK, now, at(2026, 3, 8, 0, 0)), Today);
        // 23.5 hours before, yet two days earlier
        let now = at(2026, 3, 9, 0, 0);
        assert_eq!(
            group_in(NEW_YORK, now, at(2026, 3, 7, 23, 30)),
            Previous7Days
        );

        // Clocks go back on 1 November 2026: that day has 25 hours
        let now = at(2026, 11, 1, 23, 59);
        assert_eq!(group_in(NEW_YORK, now, at(2026, 11, 1, 0, 0)), Today);
        assert_eq!(group_in(NEW_YORK, now, at(2026, 10, 31, 23, 59)), Yesterday);
        let now = at(2026, 11, 2, 0, 0);
        assert_eq!(group_in(NEW_YORK, now, at(2026, 11, 1, 0, 0)), Yesterday);
        assert_eq!(
            group_in(NEW_YORK, now, at(2026, 10, 31, 23, 59)),
            Previous7Days
        );
    }

    #[test]
    fn days_are_those_of_the_local_time_zone() {
        // 02:00 UTC on the 15th is still the 14th in New York
        let time = SystemTime::from(zoned("UTC0", at(2026, 6, 15, 2, 0)).timestamp());
        let noon = at(2026, 6, 15, 12, 0);
        assert_eq!(date_group(Some(time), &zoned("UTC0", noon)), Today);
        assert_eq!(date_group(Some(time), &zoned(NEW_YORK, noon)), Yesterday);
    }

    #[test]
    fn future_times_count_as_today_and_missing_ones_have_no_date() {
        let now = at(2026, 6, 15, 12, 0);
        for time in [
            at(2026, 6, 15, 12, 1),
            at(2026, 6, 16, 0, 0),
            at(2026, 9, 1, 0, 0),
            at(2040, 1, 1, 0, 0),
        ] {
            assert_eq!(group(now, time), Today, "{time}");
        }
        let now = zoned("UTC0", now);
        assert_eq!(date_group(None, &now), NoDate);
        // Beyond what the calendar can express
        let unrepresentable = UNIX_EPOCH + Duration::from_secs(1 << 50);
        assert_eq!(date_group(Some(unrepresentable), &now), NoDate);
    }

    #[test]
    fn date_sections_are_ordered_newest_first() {
        let ordered = [
            Today,
            Yesterday,
            Previous7Days,
            Previous30Days,
            month(5),
            month(1),
            year(2025),
            year(1999),
            NoDate,
        ];
        assert!(ordered.is_sorted_by(|a, b| a < b));
        // Whatever locale the tests run in
        let english = "en-US".parse().unwrap();
        assert_eq!(month_name(1, &english), "January");
        assert_eq!(month_name(12, &english), "December");
        assert_eq!(GroupKey::Date(month(1)).label(), month_name(1, &LOCALE));
        assert_eq!(GroupKey::Date(year(2024)).label(), "2024");
    }

    #[test]
    fn size_buckets_include_their_lower_bound() {
        use SizeGroup::{Empty, Huge, Large, Medium, Small, Tiny, Unknown};

        for (bytes, expected) in [
            (None, Unknown),
            (Some(0), Empty),
            (Some(1), Tiny),
            (Some(99_999), Tiny),
            (Some(100_000), Small),
            (Some(999_999), Small),
            (Some(1_000_000), Medium),
            (Some(99_999_999), Medium),
            (Some(100_000_000), Large),
            (Some(999_999_999), Large),
            (Some(1_000_000_000), Huge),
            (Some(u64::MAX), Huge),
        ] {
            assert_eq!(size_group(bytes), expected, "{bytes:?}");
        }
        assert!([Huge, Large, Medium, Small, Tiny, Empty, Unknown].is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn folders_come_first_and_kinds_are_alphabetical() {
        let mut keys = [
            GroupKey::Kind("PNG image".into()),
            GroupKey::Kind("Archive".into()),
            GroupKey::Folders,
            GroupKey::Kind("plain text document".into()),
        ];
        keys.sort();
        assert_eq!(
            keys.map(|key| key.label()),
            ["Folders", "Archive", "plain text document", "PNG image"]
        );
        assert!(GroupKey::Folders < GroupKey::Size(SizeGroup::Huge));
    }

    #[test]
    fn items_are_keyed_by_what_the_columns_show() {
        let entry = |metadata| Item {
            metadata,
            ..crate::item::item_from_path(std::env::temp_dir(), Default::default()).unwrap()
        };
        let folder = entry(ItemMetadata::SimpleDir { entries: 3 });
        let mut file = entry(ItemMetadata::SimpleFile { size: 2_000_000 });
        file.mime = "application/x-astrofarer-kind".parse().unwrap();
        let now = Zoned::now();

        for group_by in [GroupBy::Kind, GroupBy::Size] {
            assert_eq!(group_by.key(&folder, &now), Some(GroupKey::Folders));
        }
        assert_eq!(
            GroupBy::Kind.key(&file, &now),
            Some(GroupKey::Kind(file.type_label()))
        );
        assert_eq!(
            GroupBy::Size.key(&file, &now),
            Some(GroupKey::Size(SizeGroup::Medium))
        );
        // Folders are not set apart by date; these entries record none
        for item in [&folder, &file] {
            assert_eq!(
                GroupBy::Modified.key(item, &now),
                Some(GroupKey::Date(NoDate))
            );
            assert_eq!(GroupBy::None.key(item, &now), None);
        }
    }
}
