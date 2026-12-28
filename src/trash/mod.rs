use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::IconSizes;
use crate::item::{Item, SearchItem};
use crate::scan::SearchQuery;

#[cfg(feature = "gvfs")]
#[path = "gvfs.rs"]
mod imp;

#[cfg(not(feature = "gvfs"))]
#[path = "fallback.rs"]
mod imp;

pub use imp::*;

// from trash-rs, license MIT
/// Size of a [`TrashItem`] in bytes or entries
#[derive(Debug, Clone, Copy, Ord, PartialOrd, Eq, PartialEq, Hash)]
pub enum TrashItemSize {
    /// Number of bytes in a file
    Bytes(u64),
    /// Number of entries in a directory, non-recursive
    Entries(usize),
}

pub trait TrashExt {
    fn is_empty() -> bool {
        Self::entries() == 0
    }

    fn entries() -> usize {
        Self::try_entries().unwrap_or_else(|err| {
            log::error!("failed to get trash item count: {err}");
            0
        })
    }

    fn try_entries() -> Result<usize, String>;

    fn list() -> Result<Vec<TrashItem>, String>;

    fn purge(_item: TrashItem) -> Result<(), String>;

    fn restore(_item: TrashItem) -> Result<(), String>;

    fn trash<P: AsRef<Path>>(_path: P) -> Result<(), String>;

    fn scan(_sizes: IconSizes) -> Vec<Item>;

    fn scan_search<F: Fn(SearchItem) -> bool + Sync>(_callback: F, _query: &SearchQuery);
}

/// Choose what undoing a move to Trash puts back: for each of `paths`, the entry deleted from
/// there last, but none deleted before `since`, when the move began. Also returns the paths
/// that have no such entry.
pub fn just_trashed(
    entries: Vec<TrashItem>,
    paths: &[PathBuf],
    since: SystemTime,
) -> (Vec<TrashItem>, Vec<PathBuf>) {
    // Trash records deletion dates in whole seconds
    let since = since
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(since, |age| {
            SystemTime::UNIX_EPOCH + Duration::from_secs(age.as_secs())
        });

    let mut newest = HashMap::<PathBuf, TrashItem>::new();
    for entry in entries {
        if entry.time_deleted.is_some_and(|time| time >= since)
            && newest
                .get(&entry.original_path)
                .is_none_or(|other| other.time_deleted < entry.time_deleted)
        {
            newest.insert(entry.original_path.clone(), entry);
        }
    }

    let mut found = Vec::with_capacity(paths.len());
    let mut missing = Vec::new();
    for path in paths {
        match newest.remove(path) {
            Some(entry) => found.push(entry),
            None => missing.push(path.clone()),
        }
    }
    (found, missing)
}

fn is_trash_root(root: &Path) -> bool {
    let Some(name) = root.file_name().and_then(|x| x.to_str()) else {
        return false;
    };
    (name == "Trash" || name.starts_with(".Trash")) && root.join("info").is_dir()
}

fn trash_files_dir(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|a| a.ends_with("files") && a.parent().is_some_and(is_trash_root))
}

/// Check whether a path is inside any trash `files/` directory.
pub fn is_trash_path(path: &Path) -> bool {
    trash_files_dir(path).is_some()
}

pub struct Trash;
