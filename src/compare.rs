//! Comparing the folders of the two panes of the split view. Entries are
//! matched by their path relative to the folder each pane shows; only what the
//! panes already listed is used, so comparing reads and changes no file.
//! Files of equal size can also have their bytes compared, on request, and
//! the selected differences of one pane can be copied into the other's folder.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// Both are files of the same size and their bytes were found to differ.
    pub content_differs: bool,
}

impl Difference {
    pub const fn any(self) -> bool {
        self.one_sided || self.newer || self.size_differs || self.content_differs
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
            (self.content_differs, fl!("compare-content-differs")),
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
        .and_then(|path| {
            path.strip_prefix(base)
                .ok()
                .filter(|relative| !relative.as_os_str().is_empty())
                .or(path.file_name().map(Path::new))
        })
        .unwrap_or_else(|| Path::new(&item.name))
}

/// Two listed files of the same name and size, whose bytes only reading them
/// tells apart. Each file is kept with the time it was listed with, so the
/// verdict on a pair no longer applies once either file is listed changed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pair {
    /// In the order of their paths, so the pair is the same from either pane
    files: [(PathBuf, Option<SystemTime>); 2],
    size: u64,
}

impl Pair {
    /// The pair of `item` and `other` if both are files of the same, non-zero size.
    fn new(item: &Item, other: &Item) -> Option<Self> {
        if item.metadata.is_dir() || other.metadata.is_dir() {
            return None;
        }
        let size = item.metadata.file_size().filter(|size| *size > 0)?;
        if other.metadata.file_size() != Some(size) {
            return None;
        }
        let file = |item: &Item| Some((item.path_opt()?.clone(), item.metadata.modified()));
        let mut files = [file(item)?, file(other)?];
        files.sort();
        Some(Self { files, size })
    }

    pub fn paths(&self) -> [&Path; 2] {
        self.files.each_ref().map(|(path, _)| path.as_path())
    }

    pub const fn size(&self) -> u64 {
        self.size
    }
}

/// Whether the bytes of each compared pair differ.
pub type Verdicts = FxHashMap<Pair, bool>;

/// How `item` differs from `other`, the entry of the same name in the other pane.
fn difference(item: &Item, other: Option<&Item>, verdicts: &Verdicts) -> Difference {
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
    let content_differs = Pair::new(item, other)
        .and_then(|pair| verdicts.get(&pair).copied())
        .unwrap_or(false);
    Difference {
        one_sided: false,
        newer,
        size_differs,
        content_differs,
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
/// Files of equal size differ by their bytes where `verdicts` say so.
pub fn compare(
    (left_location, left): (&Location, &[Item]),
    (right_location, right): (&Location, &[Item]),
    verdicts: &Verdicts,
) -> Option<[Vec<Difference>; 2]> {
    let (left_base, right_base) = (base(left_location)?, base(right_location)?);
    let (left_index, right_index) = (index(left, left_base), index(right, right_base));
    let differences = |items: &[Item], base: &Path, others: &FxHashMap<&Path, &Item>| {
        items
            .iter()
            .map(|item| {
                let other = others.get(relative_name(item, base)).copied();
                difference(item, other, verdicts)
            })
            .collect()
    };
    Some([
        differences(left, left_base, &right_index),
        differences(right, right_base, &left_index),
    ])
}

/// The pairs of files of the same name and size in the two panes, whose bytes
/// may differ, or `None` when either pane does not show a folder or its search.
pub fn ambiguous_pairs(
    (left_location, left): (&Location, &[Item]),
    (right_location, right): (&Location, &[Item]),
) -> Option<Vec<Pair>> {
    let (left_base, right_base) = (base(left_location)?, base(right_location)?);
    let right_index = index(right, right_base);
    Some(
        left.iter()
            .filter_map(|item| {
                let other = right_index.get(relative_name(item, left_base))?;
                Pair::new(item, other)
            })
            .collect(),
    )
}

/// Bytes read from each file of a pair at a time, between looks at the cancel flag.
const CHUNK: usize = 64 * 1024;

/// Whether the bytes of the files of `pair` differ, reading them no further
/// than the first difference; `None` once `cancel` is set. A file that ends
/// before the other differs from it.
pub fn contents_differ(pair: &Pair, cancel: &AtomicBool) -> io::Result<Option<bool>> {
    let [a, b] = pair.paths();
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut a_buf, mut b_buf) = (vec![0; CHUNK], vec![0; CHUNK]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let a_len = fill(&mut a, &mut a_buf)?;
        let b_len = fill(&mut b, &mut b_buf)?;
        if a_buf[..a_len] != b_buf[..b_len] {
            return Ok(Some(true));
        }
        if a_len < CHUNK {
            return Ok(Some(false));
        }
    }
}

/// Reads into `buf` until it is full or the file ends; the number of bytes read.
fn fill(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(read) => len += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(len)
}

/// Compares the bytes of each of `pairs` in turn, passing each pair to
/// `report` with whether its bytes differ, or `None` when its files could not
/// be read. Stops without reporting the pair at hand once `cancel` is set, or
/// when `report` returns `false`.
pub fn compare_contents(
    pairs: Vec<Pair>,
    cancel: &AtomicBool,
    mut report: impl FnMut(Pair, Option<bool>) -> bool,
) {
    for pair in pairs {
        let verdict = match contents_differ(&pair, cancel) {
            Ok(Some(differs)) => Some(differs),
            Ok(None) => return,
            Err(err) => {
                let [a, b] = pair.paths();
                log::warn!(
                    "failed to compare {} with {}: {err}",
                    a.display(),
                    b.display()
                );
                None
            }
        };
        if cancel.load(Ordering::Relaxed) || !report(pair, verdict) {
            return;
        }
    }
}

/// What a one-way synchronization does with a selected entry that differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncAction {
    /// Copied where nothing has its name
    New,
    /// Copied onto the entry of its name, once the copy's question is answered
    Replace,
    /// Copied onto a newer file of its name, once the copy's question is answered
    ReplaceNewer,
    /// Not copied: the folder it would go in is not in the destination
    MissingFolder,
    /// Not copied: it is or holds the destination folder
    IntoItself,
    /// Not copied: a file cannot replace the destination's folder of its name
    FolderInTheWay,
    /// Not copied: a folder cannot replace the destination's file of its name
    FileInTheWay,
}

impl SyncAction {
    pub const fn copies(self) -> bool {
        matches!(self, Self::New | Self::Replace | Self::ReplaceNewer)
    }
}

/// A selected entry of a synchronization and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncEntry {
    pub source: PathBuf,
    /// Its path below the destination folder, which is its relative name
    pub relative: PathBuf,
    pub action: SyncAction,
}

/// A one-way copy of the selected differences of one pane into the other's
/// folder. Nothing is deleted, so entries found in the destination only stay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncPlan {
    /// The folder of the pane copied from
    pub from: PathBuf,
    /// The folder of the pane copied to
    pub to: PathBuf,
    /// In the order of their relative names
    pub entries: Vec<SyncEntry>,
}

impl SyncPlan {
    /// The number of entries to copy.
    pub fn copies(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.action.copies())
            .count()
    }

    /// The copies to make: each destination folder with the sources going
    /// into it, as one copy operation each, in the order of the folders.
    pub fn batches(&self) -> Vec<(PathBuf, Vec<PathBuf>)> {
        let mut batches: std::collections::BTreeMap<PathBuf, Vec<PathBuf>> =
            std::collections::BTreeMap::new();
        for entry in self.entries.iter().filter(|entry| entry.action.copies()) {
            let target = self.to.join(&entry.relative);
            let folder = target.parent().unwrap_or(&self.to).to_path_buf();
            batches
                .entry(folder)
                .or_default()
                .push(entry.source.clone());
        }
        batches.into_iter().collect()
    }
}

/// What stops the copy of `source` onto `target`, if anything: a file cannot
/// replace a folder nor a folder a file. This is the copy operation's rule
/// (`OpKind::Mkdir` and `Op::conflict` in `operation/recursive.rs`): the source
/// is judged as itself, so a link is copied as a link, and then the target is
/// judged as that operation meets it. A folder is created wherever the name
/// leads to a folder, also through a link, and fails at any other entry. A file
/// or link replaces any entry that is not a folder itself, also a link to one.
fn in_the_way(source: &Path, target: &Path) -> Option<SyncAction> {
    let is_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if is_folder(source) {
        let leads_to_folder = fs::metadata(target).map(|m| m.is_dir());
        match leads_to_folder {
            Ok(true) => None,
            Ok(false) => Some(SyncAction::FileInTheWay),
            Err(_) => fs::symlink_metadata(target)
                .is_ok()
                .then_some(SyncAction::FileInTheWay),
        }
    } else {
        is_folder(target).then_some(SyncAction::FolderInTheWay)
    }
}

/// A copy of the entries of the `from` pane for which `selected` holds and
/// which differ from the `to` pane's, into the folder of the `to` pane, or
/// `None` when either pane does not show a folder or its search. Entries are
/// matched and compared as [`compare`] does; `into_itself` tells whether a
/// source is or holds a folder. Each source and target is looked up, to tell
/// whether the target or its folder exists and whether the copy could go
/// through (see [`in_the_way`]); nothing is changed.
pub fn sync_plan(
    (from_location, from): (&Location, &[Item]),
    (to_location, to): (&Location, &[Item]),
    verdicts: &Verdicts,
    selected: impl Fn(&Item) -> bool,
    into_itself: impl Fn(&Path, &Path) -> bool,
) -> Option<SyncPlan> {
    let (from_base, to_base) = (base(from_location)?, base(to_location)?);
    let to_index = index(to, to_base);
    let mut entries: Vec<SyncEntry> = from
        .iter()
        .filter(|item| selected(item))
        .filter_map(|item| {
            let relative = relative_name(item, from_base);
            let other = to_index.get(relative).copied();
            if !difference(item, other, verdicts).any() {
                return None;
            }
            let source = item.path_opt()?.clone();
            let target = to_base.join(relative);
            let folder = target.parent().unwrap_or(to_base);
            let action = if into_itself(&source, to_base) {
                SyncAction::IntoItself
            } else if folder != to_base && !folder.is_dir() {
                SyncAction::MissingFolder
            } else if let Some(in_the_way) = in_the_way(&source, &target) {
                in_the_way
            } else if other.is_none() && fs::symlink_metadata(&target).is_err() {
                SyncAction::New
            } else if other.is_some_and(|other| {
                !other.metadata.is_dir()
                    && !item.metadata.is_dir()
                    && difference(other, Some(item), verdicts).newer
            }) {
                SyncAction::ReplaceNewer
            } else {
                SyncAction::Replace
            };
            Some(SyncEntry {
                source,
                relative: relative.to_path_buf(),
                action,
            })
        })
        .collect();
    entries.sort_by(|a, b| a.relative.cmp(&b.relative));
    Some(SyncPlan {
        from: from_base.to_path_buf(),
        to: to_base.to_path_buf(),
        entries,
    })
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
        content_differs: false,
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
        let [left_differences, right_differences] = compare(
            (&left_location, &left),
            (&right_location, &right),
            &Verdicts::default(),
        )
        .unwrap();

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

        let [left_differences, right_differences] = compare(
            (&search(&a), &left),
            (&search(&b), &right),
            &Verdicts::default(),
        )
        .unwrap();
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
        let none = Verdicts::default();
        assert!(compare((&folder, &[]), (&folder, &[]), &none).is_some());
        assert!(ambiguous_pairs((&folder, &[]), (&folder, &[])).is_some());
        for other in [Location::Trash, Location::Recents] {
            assert!(compare((&folder, &[]), (&other, &[]), &none).is_none());
            assert!(compare((&other, &[]), (&folder, &[]), &none).is_none());
            assert!(ambiguous_pairs((&folder, &[]), (&other, &[])).is_none());
        }
    }

    /// Two folders with pairs of the same name and size: `differs.txt` differs
    /// in its last byte, beyond the first chunk, `same.txt` is alike, `empty`
    /// is empty on both sides, and `short.txt` and `newer.txt` differ in size
    /// or are alike but newer on the left.
    fn equal_size_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let now = SystemTime::now();
        let long = "x".repeat(CHUNK + 10);
        file(&a, "differs.txt", &format!("{long}1"), now, 100);
        file(&b, "differs.txt", &format!("{long}2"), now, 100);
        file(&a, "same.txt", &long, now, 100);
        file(&b, "same.txt", &long, now, 100);
        file(&a, "empty", "", now, 100);
        file(&b, "empty", "", now, 100);
        file(&a, "short.txt", "short", now, 100);
        file(&b, "short.txt", "longer", now, 100);
        file(&a, "newer.txt", "same", now, 100);
        file(&b, "newer.txt", "same", now, 3700);
        (tmp, a, b)
    }

    fn names(pairs: &[Pair]) -> Vec<String> {
        let mut names: Vec<String> = pairs
            .iter()
            .map(|pair| {
                let [a, b] = pair.paths();
                assert_eq!(a.file_name(), b.file_name());
                a.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn equal_size_files_with_different_bytes_are_found_by_reading_them() {
        let (_tmp, a, b) = equal_size_folders();
        let (left_location, right_location) = (Location::Path(a), Location::Path(b));
        let (left, right) = (items(&left_location), items(&right_location));
        let left_pane = (&left_location, left.as_slice());
        let right_pane = (&right_location, right.as_slice());

        // Only files of the same non-zero size are ambiguous, the same from either side
        let pairs = ambiguous_pairs(left_pane, right_pane).unwrap();
        assert_eq!(names(&pairs), ["differs.txt", "newer.txt", "same.txt"]);
        let mut from_right = ambiguous_pairs(right_pane, left_pane).unwrap();
        from_right.sort_by(|x, y| x.files.cmp(&y.files));
        let mut sorted = pairs.clone();
        sorted.sort_by(|x, y| x.files.cmp(&y.files));
        assert_eq!(sorted, from_right);

        let mut verdicts = Verdicts::default();
        compare_contents(pairs, &AtomicBool::new(false), |pair, verdict| {
            verdicts.insert(pair, verdict.expect("both files are readable"));
            true
        });
        let mut found: Vec<_> = verdicts
            .iter()
            .map(|(pair, differs)| (names(std::slice::from_ref(pair))[0].clone(), *differs))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("differs.txt".to_owned(), true),
                ("newer.txt".to_owned(), false),
                ("same.txt".to_owned(), false),
            ]
        );

        // Both panes mark the differing pair; the size alone did not tell
        let [left_differences, right_differences] =
            compare(left_pane, right_pane, &verdicts).unwrap();
        let content = Difference {
            content_differs: true,
            ..NONE
        };
        let marked = |items: &[Item], differences: &[Difference]| -> Vec<(String, Difference)> {
            named(items, differences)
                .into_iter()
                .filter(|(_, difference)| difference.any())
                .collect()
        };
        let size = Difference {
            size_differs: true,
            ..NONE
        };
        let newer = Difference {
            newer: true,
            ..NONE
        };
        assert_eq!(
            marked(&left, &left_differences),
            [
                ("differs.txt".into(), content),
                ("newer.txt".into(), newer),
                ("short.txt".into(), size),
            ]
        );
        assert_eq!(
            marked(&right, &right_differences),
            [("differs.txt".into(), content), ("short.txt".into(), size)]
        );
        // Without the verdicts the pair looks alike
        let [unread, _] = compare(left_pane, right_pane, &Verdicts::default()).unwrap();
        assert!(
            !marked(&left, &unread)
                .iter()
                .any(|(name, _)| name == "differs.txt")
        );
    }

    #[test]
    fn a_verdict_no_longer_applies_once_a_file_is_listed_changed() {
        let (_tmp, a, b) = equal_size_folders();
        let (left_location, right_location) = (Location::Path(a.clone()), Location::Path(b));
        let (left, right) = (items(&left_location), items(&right_location));
        let pairs = ambiguous_pairs((&left_location, &left), (&right_location, &right)).unwrap();
        let mut verdicts = Verdicts::default();
        compare_contents(pairs, &AtomicBool::new(false), |pair, verdict| {
            verdicts.insert(pair, verdict.unwrap());
            true
        });

        // Rewritten with the same size: listed again, its pair has no verdict
        let long = "x".repeat(CHUNK + 10);
        file(
            &a,
            "differs.txt",
            &format!("{long}2"),
            SystemTime::now(),
            50,
        );
        let left = items(&left_location);
        let [left_differences, _] = compare(
            (&left_location, &left),
            (&right_location, &right),
            &verdicts,
        )
        .unwrap();
        let (_, difference) = named(&left, &left_differences)
            .into_iter()
            .find(|(name, _)| name == "differs.txt")
            .unwrap();
        assert!(!difference.content_differs);
        assert!(difference.newer);
    }

    #[test]
    fn comparing_contents_stops_when_cancelled() {
        let (_tmp, a, b) = equal_size_folders();
        let (left_location, right_location) = (Location::Path(a), Location::Path(b));
        let (left, right) = (items(&left_location), items(&right_location));
        let pairs = ambiguous_pairs((&left_location, &left), (&right_location, &right)).unwrap();
        assert_eq!(pairs.len(), 3);

        // Cancelled before it starts, no pair is read or reported
        let cancel = AtomicBool::new(true);
        for pair in &pairs {
            assert_eq!(contents_differ(pair, &cancel).unwrap(), None);
        }
        let mut reported = 0;
        compare_contents(pairs.clone(), &cancel, |_, _| {
            reported += 1;
            true
        });
        assert_eq!(reported, 0);

        // Cancelled after the first pair: the others are neither read nor reported
        let cancel = AtomicBool::new(false);
        let mut reported = Vec::new();
        compare_contents(pairs.clone(), &cancel, |pair, verdict| {
            reported.push((pair, verdict));
            cancel.store(true, Ordering::Relaxed);
            true
        });
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].0, pairs[0]);
        assert!(reported[0].1.is_some());

        // A receiver that went away stops it as well
        let mut reported = 0;
        compare_contents(pairs, &AtomicBool::new(false), |_, _| {
            reported += 1;
            false
        });
        assert_eq!(reported, 1);
    }

    #[test]
    fn an_unreadable_pair_has_no_verdict_and_the_others_are_compared() {
        let (_tmp, a, b) = equal_size_folders();
        let (left_location, right_location) = (Location::Path(a.clone()), Location::Path(b));
        let (left, right) = (items(&left_location), items(&right_location));
        let pairs = ambiguous_pairs((&left_location, &left), (&right_location, &right)).unwrap();
        // Removed after it was listed
        fs::remove_file(a.join("same.txt")).unwrap();
        let mut verdicts = Vec::new();
        compare_contents(pairs, &AtomicBool::new(false), |pair, verdict| {
            verdicts.push((names(std::slice::from_ref(&pair))[0].clone(), verdict));
            true
        });
        verdicts.sort();
        assert_eq!(
            verdicts,
            [
                ("differs.txt".to_owned(), Some(true)),
                ("newer.txt".to_owned(), Some(false)),
                ("same.txt".to_owned(), None),
            ]
        );
    }

    fn plan_entries(plan: &SyncPlan) -> Vec<(PathBuf, SyncAction)> {
        plan.entries
            .iter()
            .map(|entry| (entry.relative.clone(), entry.action))
            .collect()
    }

    fn never_into_itself(_: &Path, _: &Path) -> bool {
        false
    }

    #[test]
    fn a_sync_copies_the_selected_differences_one_way_and_reads_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let now = SystemTime::now();
        for dir in [&a, &b] {
            file(dir, "same.txt", "same", now, 100);
        }
        file(&a, "only-left.txt", "left", now, 100);
        file(&a, "folder/inner.txt", "inner", now, 100);
        file(&b, "only-right.txt", "right", now, 100);
        file(&a, "newer.txt", "new", now, 100);
        file(&b, "newer.txt", "old", now, 3700);
        file(&a, "older.txt", "old", now, 3700);
        file(&b, "older.txt", "newer and longer", now, 100);
        file(&a, "size.txt", "short", now, 100);
        file(&b, "size.txt", "much longer", now, 100);
        file(&a, "kind", "file", now, 100);
        fs::create_dir_all(b.join("kind")).unwrap();
        // A link to a folder and a file replace each other: a link is copied as a link
        fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), a.join("current")).unwrap();
        file(&b, "current", "file", now, 100);
        file(&a, "pointer", "file", now, 100);
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), b.join("pointer")).unwrap();
        file(&a, "unselected.txt", "left", now, 100);

        let (left_location, right_location) =
            (Location::Path(a.clone()), Location::Path(b.clone()));
        let (left, right) = (items(&left_location), items(&right_location));
        let plan = sync_plan(
            (&left_location, &left),
            (&right_location, &right),
            &Verdicts::default(),
            |item| item.name != "unselected.txt",
            never_into_itself,
        )
        .unwrap();
        assert_eq!(
            (plan.from.as_path(), plan.to.as_path()),
            (a.as_path(), b.as_path())
        );
        // Alike entries and those of the other pane are left out; nothing is deleted
        assert_eq!(
            plan_entries(&plan),
            [
                ("current".into(), SyncAction::Replace),
                ("folder".into(), SyncAction::New),
                ("kind".into(), SyncAction::FolderInTheWay),
                ("newer.txt".into(), SyncAction::Replace),
                ("older.txt".into(), SyncAction::ReplaceNewer),
                ("only-left.txt".into(), SyncAction::New),
                ("pointer".into(), SyncAction::Replace),
                ("size.txt".into(), SyncAction::Replace),
            ]
        );
        assert_eq!(plan.copies(), 7);
        let mut sources = vec![
            a.join("current"),
            a.join("folder"),
            a.join("pointer"),
            a.join("newer.txt"),
            a.join("older.txt"),
            a.join("only-left.txt"),
            a.join("size.txt"),
        ];
        sources.sort();
        assert_eq!(plan.batches(), [(b.clone(), sources)]);

        // The other way round, only the right pane's differences go left: its
        // newer.txt is older and alike in size, so it is not copied
        let plan = sync_plan(
            (&right_location, &right),
            (&left_location, &left),
            &Verdicts::default(),
            |_| true,
            never_into_itself,
        )
        .unwrap();
        assert_eq!(
            plan_entries(&plan),
            [
                ("current".into(), SyncAction::Replace),
                ("kind".into(), SyncAction::FileInTheWay),
                ("older.txt".into(), SyncAction::Replace),
                ("only-right.txt".into(), SyncAction::New),
                ("pointer".into(), SyncAction::Replace),
                ("size.txt".into(), SyncAction::Replace),
            ]
        );

        // Neither listing nor other locations give a plan
        assert!(
            sync_plan(
                (&left_location, &left),
                (&Location::Trash, &[]),
                &Verdicts::default(),
                |_| true,
                never_into_itself,
            )
            .is_none()
        );
    }

    #[test]
    fn a_sync_of_search_results_keeps_their_folders_and_skips_what_cannot_go() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let now = SystemTime::now();
        file(&a, "x.txt", "x", now, 100);
        file(&a, "sub/x.txt", "x", now, 100);
        file(&b, "sub/x.txt", "longer", now, 100);
        file(&a, "missing/x.txt", "x", now, 100);
        let results = |base: &Path, subs: &[&str]| -> Vec<Item> {
            let mut results = items(&Location::Path(base.to_path_buf()));
            results.retain(|item| !item.metadata.is_dir());
            for sub in subs {
                results.extend(items(&Location::Path(base.join(sub))));
            }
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
        let (left, right) = (results(&a, &["sub", "missing"]), results(&b, &["sub"]));
        let plan = sync_plan(
            (&search(&a), &left),
            (&search(&b), &right),
            &Verdicts::default(),
            |_| true,
            never_into_itself,
        )
        .unwrap();
        assert_eq!(
            plan_entries(&plan),
            [
                ("missing/x.txt".into(), SyncAction::MissingFolder),
                ("sub/x.txt".into(), SyncAction::Replace),
                ("x.txt".into(), SyncAction::New),
            ]
        );
        assert_eq!(plan.copies(), 2);
        assert_eq!(
            plan.batches(),
            [
                (b.clone(), vec![a.join("x.txt")]),
                (b.join("sub"), vec![a.join("sub/x.txt")]),
            ]
        );

        // A folder holding the destination is not copied into it
        let (outer, inner) = (Location::Path(a.clone()), Location::Path(a.join("sub")));
        let plan = sync_plan(
            (&outer, &items(&outer)),
            (&inner, &items(&inner)),
            &Verdicts::default(),
            |item| item.name == "sub",
            |source, to| to.starts_with(source),
        )
        .unwrap();
        assert_eq!(
            plan_entries(&plan),
            [("sub".into(), SyncAction::IntoItself)]
        );
        assert_eq!(plan.copies(), 0);
        assert!(plan.batches().is_empty());
    }
}
