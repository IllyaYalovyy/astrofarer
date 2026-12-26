//! Which file at a destination is one that the running copy or move reads or has written.
//!
//! Such a file is asked about before it is replaced, also after "Apply to all", and its original
//! stays. Not every storage numbers a file the same way for long: FAT and exFAT give a file a new
//! inode number once it left the cache, and a network mount can give each spelling of a name its
//! own. So what was written is also known by its name.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use super::move_destinations::EntryId;

/// The files of an operation. `T` tells the step that reads or has written one, which is missing
/// for an item that was renamed as a whole.
pub(super) struct OwnFiles<T> {
    by_id: HashMap<EntryId, Vec<(PathBuf, T)>>,
    /// Only what was written, by the folded path
    by_name: HashMap<String, Vec<(PathBuf, T)>>,
    /// What was written under a name that FAT can have made up for a longer one
    short_names: Vec<(PathBuf, T)>,
    /// Folders that were put in place with all they hold
    folders: Arc<HashSet<EntryId>>,
}

/// A file that may be the one at the destination, or a folder that may hold it.
struct Candidate {
    path: PathBuf,
    destination: PathBuf,
    by: Evidence,
}

/// What suggests that two paths are one entry.
#[derive(Clone, Copy, Debug)]
pub(super) enum Evidence {
    /// The storage gave both one device and inode number, which must still be so
    Identity,
    /// The names fold alike, on storage whose numbers may tell nothing
    Name,
}

/// What has to be looked up to know the owner of a destination. This can wait for the storage.
pub(super) struct Search<T> {
    candidates: Vec<Candidate>,
    owners: Vec<T>,
    parents: Vec<PathBuf>,
    folders: Arc<HashSet<EntryId>>,
}

impl<T> Default for OwnFiles<T> {
    fn default() -> Self {
        Self {
            by_id: HashMap::new(),
            by_name: HashMap::new(),
            short_names: Vec::new(),
            folders: Arc::default(),
        }
    }
}

impl<T: Clone> OwnFiles<T> {
    pub(super) fn add_source(&mut self, path: &Path, id: EntryId, owner: T) {
        let held = (path.to_path_buf(), owner);
        self.by_id.entry(id).or_default().push(held);
    }

    pub(super) fn add_written(&mut self, path: &Path, id: Option<EntryId>, owner: T) {
        if let Some(id) = id {
            self.add_source(path, id, owner.clone());
        }
        let held = (path.to_path_buf(), owner);
        if may_be_short(path) {
            self.short_names.push(held.clone());
        }
        self.by_name.entry(folded(path)).or_default().push(held);
    }

    /// Add an item that was renamed to `path`, or was there and stays.
    pub(super) fn add_delivered(&mut self, path: &Path, id: Option<EntryId>, owner: T) {
        Arc::make_mut(&mut self.folders).extend(id);
        self.add_written(path, id, owner);
    }

    /// What to look up for the file `id` at `to`, which belongs to the item placed at `root`.
    /// `None` if it cannot be a file of the operation, or only one that `ignored` tells.
    pub(super) fn search(
        &self,
        to: &Path,
        root: &Path,
        id: EntryId,
        ignored: impl Fn(&T) -> bool,
    ) -> Option<Search<T>> {
        let parents: Vec<_> = if self.folders.is_empty() {
            Vec::new()
        } else {
            to.ancestors()
                .skip(1)
                .take_while(|parent| parent.starts_with(root))
                .map(Path::to_path_buf)
                .collect()
        };
        let named = std::iter::once(to)
            .chain(parents.iter().map(PathBuf::as_path))
            .flat_map(|path| {
                let found = self.by_name.get(&folded(path));
                found.into_iter().flatten().map(move |held| (held, path))
            });
        let in_folder = |(path, _): &&(PathBuf, T)| path.parent() == to.parent();
        let short = self.short_names.iter().filter(in_folder);
        let long = may_be_short(to)
            .then(|| self.by_name.values().flatten().filter(in_folder))
            .into_iter()
            .flatten();
        let (candidates, owners): (Vec<_>, Vec<_>) = named
            .map(|(held, path)| (held, path, Evidence::Name))
            .chain(
                self.by_id
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|held| (held, to, Evidence::Identity)),
            )
            .chain(short.chain(long).map(|held| (held, to, Evidence::Identity)))
            .filter(|((_, owner), ..)| !ignored(owner))
            .map(|((path, owner), destination, by)| {
                let candidate = Candidate {
                    path: path.clone(),
                    destination: destination.to_path_buf(),
                    by,
                };
                (candidate, owner.clone())
            })
            .unzip();
        (!candidates.is_empty() || !parents.is_empty()).then(|| Search {
            candidates,
            owners,
            parents,
            folders: self.folders.clone(),
        })
    }
}

impl<T> Search<T> {
    /// Split off what looks at the storage, which is independent of the owners.
    pub(super) fn split(self) -> (impl FnOnce() -> Found + Send + 'static, Vec<T>) {
        let Self {
            candidates,
            owners,
            parents,
            folders,
        } = self;
        let look = move || {
            if let Some(index) = candidates.iter().position(Candidate::matches) {
                return Found::File(index);
            }
            // A linked folder is followed
            let delivered = parents
                .iter()
                .filter_map(|parent| fs::metadata(parent).ok())
                .any(|parent| folders.contains(&entry_id(&parent)));
            if delivered {
                Found::InDeliveredFolder
            } else {
                Found::Nothing
            }
        };
        (look, owners)
    }
}

/// The answer of the storage: the index of the owner, if the file has one.
pub(super) enum Found {
    Nothing,
    File(usize),
    InDeliveredFolder,
}

impl Candidate {
    fn matches(&self) -> bool {
        is_one_entry(&self.path, &self.destination, self.by)
    }
}

pub(super) fn entry_id(metadata: &fs::Metadata) -> EntryId {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

/// Whether two paths lead to one entry: through a linked folder, a mount, or a folder that takes
/// two spellings for one name. Two hard links of a file are two entries.
///
/// The folder decides which spellings are one name: two are two entries if it lists both. If it
/// cannot be read, they are taken as one.
pub(super) fn is_one_entry(a: &Path, b: &Path, by: Evidence) -> bool {
    let in_one_folder = is_one_folder(folder_of(a), folder_of(b), by);
    match by {
        Evidence::Name => in_one_folder && is_one_name(a, b),
        Evidence::Identity => {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            // While it is open, FAT gives the file no new number
            let _held = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
                .open(a);
            let (Ok(first), Ok(second)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
                return false;
            };
            entry_id(&first) == entry_id(&second)
                && if in_one_folder {
                    is_one_name(a, b)
                } else {
                    first.is_dir() || first.nlink() == 1
                }
        }
    }
}

fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn is_one_folder(a: &Path, b: &Path, by: Evidence) -> bool {
    let id = |folder| fs::metadata(folder).ok().map(|folder| entry_id(&folder));
    a == b
        || id(a).is_some_and(|folder| Some(folder) == id(b))
        || (matches!(by, Evidence::Name)
            && a.parent()
                .zip(b.parent())
                .is_some_and(|(a, b)| is_one_folder(a, b, by))
            && is_one_name(a, b))
}

/// Whether the names of two paths into one folder are one there.
fn is_one_name(a: &Path, b: &Path) -> bool {
    let (Some(first), Some(second)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    first == second || !lists_both(folder_of(b), first, second)
}

fn lists_both(folder: &Path, first: &OsStr, second: &OsStr) -> bool {
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    let mut missing = vec![first, second];
    entries.filter_map(Result::ok).any(|entry| {
        missing.retain(|name| *name != entry.file_name());
        missing.is_empty()
    })
}

/// `path` without what a drive may ignore in names: case, and dots and spaces at the end. Paths
/// that fold alike are only candidates for one entry.
fn folded(path: &Path) -> String {
    path.components()
        .map(|component| match component {
            Component::Normal(name) => folded_name(name),
            other => other.as_os_str().to_string_lossy().into_owned(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn folded_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .to_uppercase()
        .to_lowercase()
        .trim_end_matches(['.', ' '])
        .to_owned()
}

/// Whether the name looks like `REPORT~1.TXT`.
fn may_be_short(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.as_encoded_bytes()
            .windows(2)
            .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner of `to` in `own`, looked up by its present identity.
    fn owner(own: &OwnFiles<&'static str>, to: &Path, root: &Path) -> Option<&'static str> {
        let id = fs::symlink_metadata(to).map_or((0, 0), |entry| entry_id(&entry));
        let (look, owners) = own.search(to, root, id, |_| false)?.split();
        match look() {
            Found::Nothing => None,
            Found::File(index) => Some(owners[index]),
            Found::InDeliveredFolder => Some("folder"),
        }
    }

    #[test]
    fn two_spellings_are_one_file_unless_the_folder_lists_both() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for folder in ["one/Sub", "two/Sub", "two/sub"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "one/a.txt",
            "two/a.txt",
            "two/A.txt",
            "one/Sub/x",
            "two/Sub/x",
            "two/sub/x",
        ] {
            fs::write(root.join(file), file).unwrap();
        }
        for (written, to) in [
            ("a.txt", "A.txt"),
            ("Sub/x", "sub/x"),
            ("a.txt", "a.txt. "),
            ("Sub/x", "SUB/X."),
        ] {
            let mut own = OwnFiles::default();
            // The storage has given out new numbers since
            own.add_written(&root.join("one").join(written), None, "first");
            own.add_written(&root.join("two").join(written), None, "first");
            assert_eq!(owner(&own, &root.join("one").join(to), root), Some("first"));
            let listed = root.join("two").join(to).exists();
            let found = owner(&own, &root.join("two").join(to), root);
            assert_eq!(found, (!listed).then_some("first"), "{to}");
        }
    }

    /// Compare a file with every kind of path that may be another way to it, below `root`.
    fn compare_entries(root: &Path, ignores_case: bool) {
        for folder in ["folder", "linked", "other"] {
            for (first, second, alike) in [
                ("a.txt", "a.txt", true),
                ("a.txt", "A.txt", ignores_case),
                ("LONGNA~1.TXT", "longna~1.txt", ignores_case),
                ("LONGNA~1.TXT", "Long name.txt", false),
                ("e\u{301}.txt", "\u{e9}.txt", ignores_case),
            ] {
                for hard_links in [false, true] {
                    let tmp = tempfile::tempdir_in(root).unwrap();
                    fs::create_dir(tmp.path().join("folder")).unwrap();
                    fs::create_dir(tmp.path().join("other")).unwrap();
                    std::os::unix::fs::symlink("folder", tmp.path().join("linked")).unwrap();
                    let a = tmp.path().join("folder").join(first);
                    let b = tmp.path().join(folder).join(second);
                    let one = alike && folder != "other";
                    fs::write(&a, "a").unwrap();
                    match (one, hard_links) {
                        (true, false) => {}
                        (true, true) => fs::hard_link(&a, a.with_file_name("link")).unwrap(),
                        (false, false) => fs::write(&b, "b").unwrap(),
                        (false, true) => fs::hard_link(&a, &b).unwrap(),
                    }
                    for by in [Evidence::Identity, Evidence::Name] {
                        let case = format!("{first} {folder}/{second} {hard_links} {by:?}");
                        assert_eq!(is_one_entry(&a, &b, by), one, "{case}");
                        assert_eq!(is_one_entry(&b, &a, by), one, "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn two_paths_are_one_entry_if_the_folder_holds_one() {
        let tmp = tempfile::tempdir().unwrap();
        compare_entries(tmp.path(), false);
    }

    #[cfg(target_os = "linux")]
    #[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored case_insensitive"]
    #[test]
    fn two_spellings_are_one_entry_on_a_case_insensitive_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let drive = crate::operation::test_support::case_insensitive_drive(tmp.path());
        compare_entries(&drive, true);
        let status = std::process::Command::new("umount").arg(&drive).status();
        assert!(status.unwrap().success());
    }

    #[test]
    fn a_file_is_known_by_its_entry_and_not_by_another_hard_link() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("folder");
        fs::create_dir(&root).unwrap();
        let (file, link) = (root.join("file"), root.join("link"));
        fs::write(&file, "file").unwrap();
        fs::hard_link(&file, &link).unwrap();
        fs::write(root.join("LONGNA~1.TXT"), "short").unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let id = entry_id(&fs::metadata(&file).unwrap());

        let mut own = OwnFiles::default();
        own.add_source(&file, id, "file");
        own.add_written(&root.join("LONGNA~1.TXT"), None, "short");
        assert_eq!(owner(&own, &alias.join("file"), &alias), Some("file"));
        assert_eq!(owner(&own, &link, &root), None);
        assert_eq!(owner(&own, &alias.join("link"), &alias), None);

        let mut own = OwnFiles::default();
        let folder = entry_id(&fs::metadata(&root).unwrap());
        own.add_delivered(&root, Some(folder), "item");
        assert_eq!(owner(&own, &alias.join("link"), &alias), Some("folder"));
    }
}
