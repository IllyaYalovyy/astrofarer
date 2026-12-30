//! What goes into an archive: the selected items and everything below them, with links to folders
//! resolved so that nothing the selection shows is missing from it unnoticed.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, DirEntry, FileType};
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Component, Path, PathBuf};

use super::{Controller, OperationError, checkpoint};
use crate::fl;

/// One entry of an archive being written.
#[derive(Debug)]
pub(super) struct ArchiveItem {
    /// Where the item is read, which also gives its name in the archive.
    pub path: PathBuf,
    /// Set for an item stored as a symbolic link: what it leads to, relative to its own folder
    /// and inside the archive.
    pub link: Option<PathBuf>,
}

impl ArchiveItem {
    fn content(path: PathBuf) -> Self {
        Self { path, link: None }
    }
}

/// What an archive will hold of a selection, and what it cannot hold.
#[derive(Debug, Default)]
pub(super) struct Collected {
    pub items: Vec<ArchiveItem>,
    /// The sockets, devices and links to them that are left out, each once.
    pub left_out: BTreeSet<PathBuf>,
}

/// The folders stored whole, by where they really are, each with its path in the archive.
struct StoredFolders(HashMap<PathBuf, PathBuf>);

impl StoredFolders {
    /// Where the archive holds the folder that is really at `real`, if it does.
    fn archived(&self, real: &Path) -> Option<PathBuf> {
        real.ancestors().find_map(|ancestor| {
            let stored = self.0.get(ancestor)?;
            let below = real.strip_prefix(ancestor).ok()?;
            Some(stored.join(below))
        })
    }

    fn insert(&mut self, real: PathBuf, path: PathBuf) {
        self.0.entry(real).or_insert(path);
    }
}

/// The selected `roots`, then everything below them. Below a selected folder, a link to a folder
/// is stored as a link if the archive holds that folder anyway. Otherwise the files behind it are
/// stored in its place, as they are for a selected link and for links to files. A link that can be
/// stored neither way is refused by its name relative to `base`.
///
/// Sockets and devices have no content to store, so they and links to them are left out.
pub(super) fn collect(
    roots: Vec<PathBuf>,
    base: &Path,
    controller: &Controller,
) -> Result<Collected, OperationError> {
    collect_from(roots, base, controller, |folder| fs::read_dir(folder))
}

/// [`collect`], with `open` giving the entries of a folder.
fn collect_from<Entries: Iterator<Item = io::Result<DirEntry>>>(
    roots: Vec<PathBuf>,
    base: &Path,
    controller: &Controller,
    open: impl Fn(&Path) -> io::Result<Entries>,
) -> Result<Collected, OperationError> {
    let unreadable = |path: &Path, error: io::Error| {
        OperationError::from_err(read_failure(path, base, &error), controller)
    };
    // Each folder is read to its end at once, so that a deep tree does not keep a folder open for
    // every level
    let list = |folder: &Path| -> Result<Vec<(PathBuf, FileType)>, OperationError> {
        let mut entries = Vec::new();
        for entry in open(folder).map_err(|e| unreadable(folder, e))? {
            checkpoint(controller)?;
            let entry = entry.map_err(|e| unreadable(folder, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| unreadable(&path, e))?;
            entries.push((path, kind));
        }
        Ok(entries)
    };

    let mut stored = StoredFolders(HashMap::new());
    let mut selected = Vec::new();
    let mut to_walk = VecDeque::new();
    let mut collected = Collected::default();
    for path in roots {
        if path.is_symlink() {
            resolve(&path, base, controller)?;
        }
        if leads_to_special_file(&path) {
            collected.left_out.insert(path);
            continue;
        }
        if path.is_dir() {
            let real = path.canonicalize().map_err(|e| unreadable(&path, e))?;
            stored.insert(real.clone(), path.clone());
            selected.push(real.clone());
            to_walk.push_back((path.clone(), real));
        }
        collected.items.push(ArchiveItem::content(path));
    }

    let Collected { items, left_out } = &mut collected;
    while let Some((folder, real_folder)) = to_walk.pop_front() {
        // The next entry is the last one here, so a folder's contents come right after it
        let mut pending = list(&folder)?;
        pending.reverse();
        while let Some((path, kind)) = pending.pop() {
            checkpoint(controller)?;
            if !kind.is_symlink() {
                if is_special(kind) {
                    left_out.insert(path);
                    continue;
                }
                if kind.is_dir() {
                    pending.extend(list(&path)?.into_iter().rev());
                }
                items.push(ArchiveItem::content(path));
                continue;
            }
            let real = resolve(&path, base, controller)?;
            if leads_to_special_file(&real) {
                left_out.insert(path);
            } else if !real.is_dir() {
                items.push(ArchiveItem::content(path));
            } else if let Some(target) = stored.archived(&real) {
                let link = Some(relative_target(&path, &target));
                items.push(ArchiveItem { path, link });
            } else if real_folder.starts_with(&real)
                || selected.iter().any(|root| root.starts_with(&real))
            {
                let message = fl!(
                    "archive-link-above",
                    name = name_in(&path, base),
                    target = real.to_string_lossy()
                );
                return Err(OperationError::from_err(message, controller));
            } else {
                stored.insert(real.clone(), path.clone());
                to_walk.push_back((path.clone(), real));
                items.push(ArchiveItem::content(path));
            }
        }
    }
    Ok(collected)
}

fn is_special(kind: FileType) -> bool {
    kind.is_socket() || kind.is_char_device() || kind.is_block_device()
}

/// What cannot be examined is no special file: reading it later tells why.
fn leads_to_special_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| is_special(meta.file_type()))
}

/// An entry name, relative to `base`, that `items` would add to an archive more than once.
pub(super) fn duplicate_entry<'a>(items: &'a [ArchiveItem], base: &Path) -> Option<&'a Path> {
    let mut names = HashSet::new();
    items
        .iter()
        .filter_map(|item| item.path.strip_prefix(base).ok())
        .find(|name| !names.insert(*name))
}

/// Names the items at `paths`, or as many of them as `limit` allows and the number of the others.
pub(super) fn name_list(paths: &[PathBuf], base: &Path, limit: usize) -> String {
    let (named, others) = paths.split_at(paths.len().min(limit));
    let names: Vec<_> = named
        .iter()
        .map(|path| format!("\"{}\"", name_in(path, base)))
        .collect();
    let names = names.join(", ");
    if others.is_empty() {
        names
    } else {
        fl!("names-and-others", names = names, others = others.len())
    }
}

/// Names the item at `path`, which could not be read because of `error`.
pub(super) fn read_failure(path: &Path, base: &Path, error: &io::Error) -> String {
    fl!(
        "archive-read-failed",
        name = name_in(path, base),
        error = error.to_string()
    )
}

/// Names the item at `path`, which ended before the length it had when it was opened.
pub(super) fn cut_short(path: &Path, base: &Path) -> String {
    fl!("archive-file-cut-short", name = name_in(path, base))
}

/// What the link at `path` finally leads to, or a refusal that names the link.
fn resolve(path: &Path, base: &Path, controller: &Controller) -> Result<PathBuf, OperationError> {
    path.canonicalize().map_err(|error: io::Error| {
        log::warn!("cannot follow {}: {error}", path.display());
        let target = fs::read_link(path).unwrap_or_default();
        let message = fl!(
            "archive-link-broken",
            name = name_in(path, base),
            target = target.to_string_lossy()
        );
        OperationError::from_err(message, controller)
    })
}

fn name_in(path: &Path, base: &Path) -> String {
    let name = path.strip_prefix(base).unwrap_or(path);
    name.to_string_lossy().into_owned()
}

/// The way from the folder of the link at `link` to `target`, both being paths in the archive.
fn relative_target(link: &Path, target: &Path) -> PathBuf {
    let folder = link.parent().unwrap_or(link);
    let shared = folder
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let up = folder
        .components()
        .skip(shared)
        .map(|_| Component::ParentDir);
    let relative: PathBuf = up.chain(target.components().skip(shared)).collect();
    if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// Network shares open a folder without asking the server, which then refuses to list it.
    #[test]
    fn a_folder_that_opens_but_cannot_be_listed_is_named() {
        for (name, listed_before) in [
            ("project/link", 0),
            ("project/link/folder", 0),
            ("project/link/folder", 1),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            fs::create_dir_all(root.join("team/folder")).unwrap();
            fs::write(root.join("team/folder/file"), "file").unwrap();
            fs::create_dir(root.join("project")).unwrap();
            symlink("../team", root.join("project/link")).unwrap();
            let refused = root.join(name);
            let denied = || io::Error::from_raw_os_error(libc::EACCES);

            let error = collect_from(
                vec![root.join("project")],
                root,
                &Controller::default(),
                |folder| {
                    let (listed, refusal) = if folder == refused {
                        (listed_before, Some(Err(denied())))
                    } else {
                        (usize::MAX, None)
                    };
                    Ok(fs::read_dir(folder)?.take(listed).chain(refusal))
                },
            )
            .unwrap_err();

            assert_eq!(
                error.to_string(),
                fl!(
                    "archive-read-failed",
                    name = name,
                    error = denied().to_string()
                )
            );
        }
    }

    /// The order of the entries is part of what an archive is.
    #[test]
    fn items_come_in_the_order_of_a_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        for folder in ["b/deep/deeper", "a/empty", "c/x", "c/y"] {
            fs::create_dir_all(project.join(folder)).unwrap();
        }
        for file in [
            "z",
            "b/2",
            "b/deep/1",
            "b/deep/deeper/0",
            "a/3",
            "c/x/4",
            "m",
        ] {
            fs::write(project.join(file), file).unwrap();
        }

        let collected = collect(vec![project.clone()], tmp.path(), &Controller::default()).unwrap();

        let paths: Vec<_> = collected.items.into_iter().map(|item| item.path).collect();
        let walked: Vec<_> = walkdir::WalkDir::new(&project)
            .into_iter()
            .map(|entry| entry.unwrap().into_path())
            .collect();
        assert_eq!(paths, walked);
    }
}
