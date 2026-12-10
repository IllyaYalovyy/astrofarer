//! Comparing the folders of the two panes of the split view. Entries are
//! matched by their path relative to the folder each pane shows; only what the
//! panes already listed is used, so comparing reads and changes no file.

use std::path::Path;
use std::time::{Duration, SystemTime};

use cosmic::{Theme, iced::widget::text};
use rustc_hash::FxHashMap;

use crate::fl;
use crate::item::Item;
use crate::location::{Location, SearchLocation};

/// Modification times closer than this count as equal: FAT stores them in two
/// second steps, so a copy on such a drive would otherwise look newer.
pub const TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// How an entry differs from the entry of the same relative name in the other pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    /// The other pane has no entry of this name, or one of the other kind
    /// (a folder where this is a file, or the reverse).
    pub one_sided: bool,
    /// Both are files and this one was modified later.
    pub newer: bool,
    /// Both are files and their sizes differ.
    pub size_differs: bool,
}

impl Difference {
    pub const fn any(self) -> bool {
        self.one_sided || self.newer || self.size_differs
    }

    /// Style of the name: being one-sided outweighs being newer, which
    /// outweighs a different size, so names show it whatever columns are shown.
    pub fn name_style(self) -> fn(&Theme) -> text::Style {
        if self.one_sided {
            one_sided_text
        } else if self.newer {
            newer_text
        } else {
            size_text
        }
    }

    /// The differences in words, for tooltips.
    pub fn description(self) -> Option<String> {
        let parts: Vec<String> = [
            (self.one_sided, fl!("compare-one-sided")),
            (self.newer, fl!("compare-newer")),
            (self.size_differs, fl!("compare-size-differs")),
        ]
        .into_iter()
        .filter_map(|(differs, part)| differs.then_some(part))
        .collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// The folder whose entries a pane at `location` lists, if it can be compared.
fn base(location: &Location) -> Option<&Path> {
    match location {
        Location::Path(path) | Location::Search(SearchLocation::Path(path), ..) => Some(path),
        _ => None,
    }
}

/// The name by which `item` is matched: its path below `base`, which is its
/// name in a folder and its path from the searched folder in search results.
fn relative_name<'a>(item: &'a Item, base: &Path) -> &'a Path {
    item.path_opt()
        .and_then(|path| path.strip_prefix(base).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(&item.name))
}

/// How `item` differs from `other`, the entry of the same name in the other pane.
fn difference(item: &Item, other: Option<&Item>) -> Difference {
    let Some(other) = other.filter(|other| other.metadata.is_dir() == item.metadata.is_dir())
    else {
        return Difference {
            one_sided: true,
            ..Difference::default()
        };
    };
    if item.metadata.is_dir() {
        // Folders are matched by name only: their contents are not walked
        return Difference::default();
    }
    let newer = match (item.metadata.modified(), other.metadata.modified()) {
        (Some(mine), Some(theirs)) => is_newer(mine, theirs),
        _ => false,
    };
    let size_differs = match (item.metadata.file_size(), other.metadata.file_size()) {
        (Some(mine), Some(theirs)) => mine != theirs,
        _ => false,
    };
    Difference {
        one_sided: false,
        newer,
        size_differs,
    }
}

fn is_newer(mine: SystemTime, theirs: SystemTime) -> bool {
    mine.duration_since(theirs)
        .is_ok_and(|later| later >= TIME_TOLERANCE)
}

/// The items of a pane by their relative names.
fn index<'a>(items: &'a [Item], base: &Path) -> FxHashMap<&'a Path, &'a Item> {
    items
        .iter()
        .map(|item| (relative_name(item, base), item))
        .collect()
}

/// The differences of the items of two panes, in the order of each pane's
/// items, or `None` when either pane does not show a folder or its search.
pub fn compare(
    (left_location, left): (&Location, &[Item]),
    (right_location, right): (&Location, &[Item]),
) -> Option<[Vec<Difference>; 2]> {
    let (left_base, right_base) = (base(left_location)?, base(right_location)?);
    let (left_index, right_index) = (index(left, left_base), index(right, right_base));
    let differences = |items: &[Item], base: &Path, others: &FxHashMap<&Path, &Item>| {
        items
            .iter()
            .map(|item| difference(item, others.get(relative_name(item, base)).copied()))
            .collect()
    };
    Some([
        differences(left, left_base, &right_index),
        differences(right, right_base, &left_index),
    ])
}

/// Text of an entry found in one pane only.
pub fn one_sided_text(theme: &Theme) -> text::Style {
    colored(theme, theme.cosmic().success_text_color().into())
}

/// Modification time of the newer of two files.
pub fn newer_text(theme: &Theme) -> text::Style {
    colored(theme, theme.cosmic().warning_text_color().into())
}

/// Size of two files of different sizes.
pub fn size_text(theme: &Theme) -> text::Style {
    colored(theme, theme.cosmic().accent_text_color().into())
}

fn colored(theme: &Theme, color: cosmic::iced::Color) -> text::Style {
    text::Catalog::style(theme, &cosmic::theme::Text::Color(color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::path::PathBuf;

    use crate::config::IconSizes;

    /// Writes `contents` to `dir/name`, modified `age` seconds before `now`.
    fn file(dir: &Path, name: &str, contents: &str, now: SystemTime, age: u64) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(age))
            .unwrap();
    }

    fn items(location: &Location) -> Vec<Item> {
        let (_, items) = location.scan(IconSizes::default());
        items
    }

    fn named(items: &[Item], differences: &[Difference]) -> Vec<(String, Difference)> {
        let mut named: Vec<_> = items
            .iter()
            .map(|item| item.name.clone())
            .zip(differences.iter().copied())
            .collect();
        named.sort_by(|a, b| a.0.cmp(&b.0));
        named
    }

    const NONE: Difference = Difference {
        one_sided: false,
        newer: false,
        size_differs: false,
    };
    const ONE_SIDED: Difference = Difference {
        one_sided: true,
        ..NONE
    };

    #[test]
    fn entries_are_matched_by_name_and_compared_by_time_and_size() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let now = SystemTime::now();
        for dir in [&a, &b] {
            file(dir, "same.txt", "same", now, 100);
            fs::create_dir_all(dir.join("folder")).unwrap();
        }
        file(&a, "only-left.txt", "left", now, 100);
        file(&b, "only-right.txt", "right", now, 100);
        // Same size, modified an hour apart
        file(&a, "newer.txt", "new", now, 100);
        file(&b, "newer.txt", "old", now, 3700);
        // Same time, different size
        file(&a, "size.txt", "short", now, 100);
        file(&b, "size.txt", "much longer", now, 100);
        // Newer and bigger on the right
        file(&a, "both.txt", "old", now, 3700);
        file(&b, "both.txt", "new and bigger", now, 100);
        // One second apart counts as the same time
        file(&a, "tolerance.txt", "same", now, 100);
        file(&b, "tolerance.txt", "same", now, 101);
        // A file on the left, a folder on the right
        file(&a, "kind", "file", now, 100);
        fs::create_dir_all(b.join("kind")).unwrap();
        // The same names in different case are different entries
        file(&a, "Case.txt", "same", now, 100);
        file(&b, "case.txt", "same", now, 100);

        let (left_location, right_location) = (Location::Path(a), Location::Path(b));
        let (left, right) = (items(&left_location), items(&right_location));
        let [left_differences, right_differences] =
            compare((&left_location, &left), (&right_location, &right)).unwrap();

        let newer = Difference {
            newer: true,
            ..NONE
        };
        let size = Difference {
            size_differs: true,
            ..NONE
        };
        assert_eq!(
            named(&left, &left_differences),
            [
                ("Case.txt".into(), ONE_SIDED),
                ("both.txt".into(), size),
                ("folder".into(), NONE),
                ("kind".into(), ONE_SIDED),
                ("newer.txt".into(), newer),
                ("only-left.txt".into(), ONE_SIDED),
                ("same.txt".into(), NONE),
                ("size.txt".into(), size),
                ("tolerance.txt".into(), NONE),
            ]
        );
        assert_eq!(
            named(&right, &right_differences),
            [
                (
                    "both.txt".into(),
                    Difference {
                        newer: true,
                        size_differs: true,
                        ..NONE
                    }
                ),
                ("case.txt".into(), ONE_SIDED),
                ("folder".into(), NONE),
                ("kind".into(), ONE_SIDED),
                ("newer.txt".into(), NONE),
                ("only-right.txt".into(), ONE_SIDED),
                ("same.txt".into(), NONE),
                ("size.txt".into(), size),
                ("tolerance.txt".into(), NONE),
            ]
        );
    }

    #[test]
    fn search_results_are_matched_by_their_path_from_the_searched_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let now = SystemTime::now();
        file(&a, "x.txt", "x", now, 100);
        file(&a, "sub/x.txt", "x", now, 100);
        file(&b, "sub/x.txt", "longer", now, 100);
        // Results from the searched folder and from its subfolder
        let results = |base: &Path| -> Vec<Item> {
            let mut results = items(&Location::Path(base.to_path_buf()));
            results.retain(|item| !item.metadata.is_dir());
            results.extend(items(&Location::Path(base.join("sub"))));
            results
        };
        let search = |base: &Path| {
            Location::Search(
                SearchLocation::Path(base.to_path_buf()),
                "x".into(),
                false,
                std::time::Instant::now(),
            )
        };
        let (left, right) = (results(&a), results(&b));
        assert_eq!(left.len(), 2);

        let [left_differences, right_differences] =
            compare((&search(&a), &left), (&search(&b), &right)).unwrap();
        let size = Difference {
            size_differs: true,
            ..NONE
        };
        let by_path =
            |items: &[Item], differences: Vec<Difference>| -> Vec<(PathBuf, Difference)> {
                let mut by_path: Vec<_> = items
                    .iter()
                    .map(|item| item.path_opt().unwrap().clone())
                    .zip(differences)
                    .collect();
                by_path.sort_by(|a, b| a.0.cmp(&b.0));
                by_path
            };
        assert_eq!(
            by_path(&left, left_differences),
            [(a.join("sub/x.txt"), size), (a.join("x.txt"), ONE_SIDED)]
        );
        assert_eq!(
            by_path(&right, right_differences),
            [(b.join("sub/x.txt"), size)]
        );
    }

    #[test]
    fn only_folders_and_their_searches_are_compared() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = Location::Path(tmp.path().to_path_buf());
        assert!(compare((&folder, &[]), (&folder, &[])).is_some());
        for other in [Location::Trash, Location::Recents] {
            assert!(compare((&folder, &[]), (&other, &[])).is_none());
            assert!(compare((&other, &[]), (&folder, &[])).is_none());
        }
    }
}
