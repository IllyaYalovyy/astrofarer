// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

#[cfg(feature = "gvfs")]
use super::ControllerState;
use super::copy_checkpoint::{self, CONFIRM_EVERY, Checkpoint, FileIdentity, LockedCopy};
use super::destination::{self, Stage};
use super::move_destinations::{self, MoveDestinations};
use super::source_removal::{Commit, SourceStamp, may_remove_source};
use super::tree_checkpoint::{self, Content, TreeRecord};
use super::verify::{self, Interrupted};
use super::{Controller, OperationSelection, ReplaceResult, unique_path};
use crate::fl;
use crate::operation::{OperationError, OperationErrorType, SYNC_BATCH, sync_to_disk};
use anyhow::Context as AnyhowContext;
use astrofarer_core::progress::ProgressSnapshot;
use compio::BufResult;
use compio::buf::{IntoInner, IoBuf};
use compio::driver::ToSharedFd;
use compio::driver::op::AsyncifyFd;
use compio::io::{AsyncReadAt, AsyncWriteAtExt};
use cosmic::iced::futures;
#[cfg(feature = "gvfs")]
use futures::FutureExt;
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::future::Future;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

#[cfg(feature = "gvfs")]
use gio::prelude::{CancellableExt, FileExt, FileExtManual};

#[derive(thiserror::Error, Debug)]
pub enum GioCopyError {
    #[error("{0}")]
    Controller(OperationError),
    #[cfg(feature = "gvfs")]
    #[error("gio copy failed: {0}")]
    GLib(#[from] glib::Error),
}

fn is_gvfs_fuse_path(path: &std::path::Path) -> bool {
    dirs::runtime_dir().is_some_and(|dir| path.starts_with(dir.join("gvfs")))
}

/// A step of a move that gives the destination its content or name was not answered, so it may
/// or may not have happened. Holds the cause.
#[derive(thiserror::Error, Debug)]
#[error("{0}")]
struct Unconfirmed(String);

/// Something took the free name chosen for the destination after it was checked.
#[derive(Debug)]
struct NameTaken(PathBuf);

impl std::fmt::Display for NameTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.0.display().to_string();
        f.write_str(&fl!("destination-name-taken", path = path))
    }
}

impl Error for NameTaken {}

/// Whether a file could not be created because something has its name.
fn already_exists(error: &(dyn Error + 'static)) -> bool {
    #[cfg(feature = "gvfs")]
    if let Some(GioCopyError::GLib(cause)) = error.downcast_ref() {
        return cause.matches(gio::IOErrorEnum::Exists);
    }
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|err| err.kind() == io::ErrorKind::AlreadyExists)
}

/// What to add to the error of a step.
enum Note {
    /// Where something may be left, which is shown even after a cancellation
    LeftBehind(String),
    /// How to go on
    Advice(String),
}

/// `error` with `note` added. The note does not hide that the outcome is uncertain.
fn with_note(error: OperationError, note: Note) -> OperationError {
    let kind = match (error.kind, note) {
        (OperationErrorType::Unconfirmed(message), Note::LeftBehind(note) | Note::Advice(note)) => {
            OperationErrorType::Unconfirmed(format!("{message}\n{note}"))
        }
        (
            OperationErrorType::Generic(message) | OperationErrorType::LeftBehind(message),
            Note::LeftBehind(note),
        ) => OperationErrorType::LeftBehind(format!("{message}\n{note}")),
        (OperationErrorType::Generic(message), Note::Advice(note)) => {
            OperationErrorType::Generic(format!("{message}\n{note}"))
        }
        (kind, _) => kind,
    };
    OperationError { kind }
}

/// What the current write left under the name it was given.
#[derive(Clone, Copy, Default)]
enum Written {
    /// Nothing of its own
    #[default]
    Nothing,
    /// A file under a temporary name that nothing else uses, with its identity where it was
    /// created here rather than by GIO
    Temporary(Option<EntryId>),
    /// The file with this identity
    Created(EntryId),
    /// Perhaps a file, which cannot be told from one that something else put there: GIO does not
    /// say which file it made, and its mounts give every file of a name the same identity
    Unknown,
}

/// The cause of a failed GIO copy, unless GIO says why it did not happen.
#[cfg(feature = "gvfs")]
fn unanswered_gio<'a>(error: &'a (dyn Error + 'static)) -> Option<&'a glib::Error> {
    use gio::IOErrorEnum;

    let Some(GioCopyError::GLib(cause)) = error.downcast_ref::<GioCopyError>() else {
        return None;
    };
    // Errors of other domains come from reaching the GVFS daemon
    let unanswered = cause.kind::<IOErrorEnum>().is_none_or(|kind| {
        matches!(
            kind,
            IOErrorEnum::Failed
                | IOErrorEnum::TimedOut
                | IOErrorEnum::BrokenPipe
                | IOErrorEnum::NotConnected
                | IOErrorEnum::HostUnreachable
                | IOErrorEnum::NetworkUnreachable
                | IOErrorEnum::DbusError
        )
    });
    unanswered.then_some(cause)
}

/// A failed GIO copy as [`Unconfirmed`], unless GIO says why it did not happen.
#[cfg(feature = "gvfs")]
fn unconfirmed_gio(error: Box<dyn Error>) -> Box<dyn Error> {
    match unanswered_gio(error.as_ref()).map(ToString::to_string) {
        Some(cause) => Box::new(Unconfirmed(cause)),
        None => error,
    }
}

/// Whether `error`, or what caused it, tells that storage was disconnected.
fn lost_connection(error: &(dyn Error + 'static)) -> bool {
    #[cfg(feature = "gvfs")]
    if unanswered_gio(error).is_some() {
        return true;
    }
    std::iter::successors(Some(error), |&error| error.source()).any(|error| {
        error
            .downcast_ref::<io::Error>()
            .is_some_and(destination::disconnected)
    })
}

/// Minimum time between progress callbacks and cancellation checks while copying.
#[cfg(not(test))]
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
/// Tests check for cancellation after every chunk.
#[cfg(test)]
const PROGRESS_INTERVAL: Duration = Duration::ZERO;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveSource {
    Directory,
    Other,
}

/// A directory can be shared by a merge. Only a write to that exact path
/// needs to vacate it. Files and links also obstruct writes below their path.
fn blocking_sources<'a>(
    sources: &'a HashMap<PathBuf, MoveSource>,
    op: &Op,
) -> impl Iterator<Item = &'a Path> {
    op.to.ancestors().filter_map(move |candidate| {
        let (path, kind) = sources.get_key_value(candidate)?;
        (path != &op.from
            && (*kind != MoveSource::Directory
                || (*path == op.to && !matches!(op.kind, OpKind::Mkdir))))
        .then_some(path.as_path())
    })
}

/// A child that will take an ancestor directory's name must leave that directory
/// before it can be removed. Save the child under a free sibling name first.
async fn stage_ancestor_moves(
    ops: &mut Vec<(usize, Op)>,
    items: &[(PathBuf, PathBuf)],
    destinations: &mut MoveDestinations,
    controller: &Controller,
) -> Result<(), OperationError> {
    let children: Vec<_> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, (item, op))| {
            (matches!(op.kind, OpKind::Move { .. } | OpKind::Symlink { .. })
                && op.from != op.to
                && op.from.starts_with(&op.to)
                && op.to.starts_with(&items[*item].0)
                && !op.skipped.keep_source.get())
            .then_some(i)
        })
        .collect();
    if children.is_empty() {
        return Ok(());
    }
    for (_, op) in ops.iter() {
        destinations.reserve(&op.to);
    }
    for index in children {
        let (item, op) = &mut ops[index];
        let parent = op.to.parent().expect("source directory has a parent");
        let sibling = destinations.keep_both(&op.from, parent, controller).await?;
        let target = std::mem::replace(&mut op.to, sibling.clone());
        let publish = (
            *item,
            Op {
                kind: OpKind::PublishStaged,
                from: sibling,
                to: target,
                skipped: op.skipped.clone(),
                is_cleanup: false,
                bytes: 0,
                planned_link: None,
            },
        );
        ops.push(publish);
    }
    Ok(())
}

/// Schedule the existing cleanup before writes that need its source path.
/// A directory's cleanup follows publication and the cleanup of its children.
fn order_move_dependencies(
    ops: &mut Vec<(usize, Op)>,
    sources: &HashMap<PathBuf, MoveSource>,
) -> Result<HashSet<PathBuf>, &'static str> {
    if !ops
        .iter()
        .any(|(_, op)| !op.is_cleanup && blocking_sources(sources, op).next().is_some())
    {
        return Ok(HashSet::new());
    }

    let mut publications = HashMap::new();
    let mut cleanups = HashMap::new();
    for (index, (_, op)) in ops.iter().enumerate() {
        if op.is_cleanup {
            cleanups.insert(op.from.as_path(), index);
        } else {
            publications.insert(op.from.as_path(), index);
        }
    }

    let mut early = HashSet::new();
    let mut dependents = vec![Vec::new(); ops.len()];
    let mut blockers = vec![0; ops.len()];
    let mut before = |first: usize, second: usize| {
        dependents[first].push(second);
        blockers[second] += 1;
    };
    for (index, (item, op)) in ops.iter().enumerate() {
        if op.is_cleanup {
            before(publications[op.from.as_path()], index);
        } else {
            for path in blocking_sources(sources, op) {
                let source = cleanups.get(path).copied().unwrap_or(publications[path]);
                before(source, index);
                early.insert(path.to_path_buf());
            }
        }

        if let Some(parent) = op.from.parent() {
            let steps = if op.is_cleanup {
                &cleanups
            } else {
                &publications
            };
            if let Some(&parent) = steps.get(parent)
                && ops[parent].0 == *item
            {
                if op.is_cleanup {
                    before(index, parent);
                } else {
                    before(parent, index);
                }
            }
        }
    }

    let priority = |index: usize| {
        let op = &ops[index].1;
        let retire = op.is_cleanup && op.from.ancestors().any(|path| early.contains(path));
        (!retire, index)
    };
    let mut ready: BTreeSet<_> = (0..ops.len())
        .filter(|&index| blockers[index] == 0)
        .map(priority)
        .collect();
    let mut order = Vec::with_capacity(ops.len());
    while let Some((_, index)) = ready.pop_first() {
        order.push(index);
        for &dependent in &dependents[index] {
            blockers[dependent] -= 1;
            if blockers[dependent] == 0 {
                ready.insert(priority(dependent));
            }
        }
    }
    if order.len() != ops.len() {
        return Err("move entries need each other's source paths");
    }

    let mut unordered: Vec<_> = ops.drain(..).map(Some).collect();
    for index in order {
        ops.push(unordered[index].take().expect("step scheduled once"));
    }
    Ok(early)
}

/// Bytes per second that copies are slowed down to, or zero for full speed. Evidence runs set
/// it to have time to watch a small copy, instead of copying more data.
#[cfg(test)]
pub(crate) static COPY_THROTTLE: AtomicU64 = AtomicU64::new(0);

/// Wait as long as copying `count` bytes takes at the throttled speed.
#[cfg(test)]
async fn throttle_copy(count: u64) {
    let rate = COPY_THROTTLE.load(Ordering::Relaxed);
    if rate > 0 {
        let wait = Duration::from_secs_f64(count as f64 / rate as f64);
        _ = compio::runtime::spawn_blocking(move || std::thread::sleep(wait)).await;
    }
}

/// What to tell about `path`, where a failed write may have left something.
fn left_note(path: &Path) -> Note {
    let path = path.display().to_string();
    Note::LeftBehind(fl!("partial-left-behind", path = path))
}

/// The `file` just created at `path`, if it can be recognized there later.
async fn created_file(file: &compio::fs::File, path: &Path) -> Written {
    if !is_gvfs_fuse_path(path)
        && let Ok(metadata) = file.metadata().await
    {
        use std::os::unix::fs::MetadataExt;
        return Written::Created((metadata.dev(), metadata.ino()));
    }
    Written::Unknown
}

/// Unused name beside `final_path`, used to build a replacement before it is moved into place.
fn temp_path_beside(final_path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        ".astrofarer-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    match final_path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Whether both paths (following symlinks) are the same file on disk.
fn is_same_file(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (fs::metadata(a)?, fs::metadata(b)?);
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

/// The Linux mount ID of a path, without following a final symlink.
#[cfg(target_os = "linux")]
fn mount_id(path: &Path) -> io::Result<u64> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};

    let stat = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)?;
    if stat.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "mount ID unavailable",
        ));
    }
    Ok(stat.stx_mnt_id)
}

fn write_directory(path: &Path, directory: bool) -> &Path {
    if directory {
        path
    } else {
        path.parent().unwrap_or(Path::new("."))
    }
}

/// Where a source entry lies against the folder a drag writes it to. A drag copies, keeping
/// the source, to another device or mount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Placement {
    OtherDevice,
    OtherMount,
    Same,
    Unknown,
}

/// Where the source entry `from`, with `metadata`, lies against `directory`, on
/// `destination_device`. Mounts are only compared when `mounts` is set.
pub(super) fn placement(
    from: &Path,
    metadata: Option<&fs::Metadata>,
    destination_device: Option<u64>,
    directory: &Path,
    mounts: bool,
) -> Placement {
    let device = metadata.and_then(device_of);
    if let (Some(device), Some(destination_device)) = (device, destination_device)
        && device != destination_device
    {
        return Placement::OtherDevice;
    }
    if !mounts {
        return if device.is_some() && destination_device.is_some() {
            Placement::Same
        } else {
            Placement::Unknown
        };
    }
    match same_mount(from, directory) {
        Some(true) => Placement::Same,
        Some(false) => Placement::OtherMount,
        None => Placement::Unknown,
    }
}

/// A bind mount can have the same device number as the source.
fn same_mount(from: &Path, directory: &Path) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let from = mount_id(from).ok()?;
        for ancestor in directory.ancestors() {
            match mount_id(&ancestor.join(".")) {
                Ok(to) => return Some(from == to),
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (from, directory);
    None
}

type EntryId = (u64, u64);

fn entry_id(metadata: &fs::Metadata) -> Option<EntryId> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

fn regular_entry_id(metadata: &fs::Metadata) -> Option<EntryId> {
    metadata.is_file().then(|| entry_id(metadata)).flatten()
}

/// If the destination is already another hard link to the source, stamp the inode we compared.
fn existing_move_link(
    from: &Path,
    to: &Path,
    cleanup: &CleanupEntries,
    expected: Option<EntryId>,
    keep_source: bool,
) -> io::Result<Option<SourceStamp>> {
    #[cfg(target_os = "linux")]
    {
        let (source, destination) = (fs::symlink_metadata(from)?, fs::symlink_metadata(to)?);
        let same_link = source.is_file()
            && destination.is_file()
            && entry_id(&source) == entry_id(&destination);
        if expected.is_some() && (!same_link || entry_id(&source) != expected) {
            return Err(io::Error::other(
                "kept the source: the hard-link pair changed before Replace",
            ));
        }
        if !same_link {
            return Ok(None);
        }

        // Appending `.` by replacing the name also works for paths in the working directory.
        let (from_dir, to_dir) = (from.with_file_name("."), to.with_file_name("."));
        let (from_mount, to_mount) = (mount_id(from)?, mount_id(to)?);
        // A file bind mount can expose the same inode without adding a directory entry.
        if from_mount != mount_id(&from_dir)? || to_mount != mount_id(&to_dir)? {
            return Ok(None);
        }
        if cleanup.affects_path(to, false)?
            || if keep_source {
                destination_depends_on_source(from, to, false)?
            } else {
                !cleanup.parent_matches(from)?
            }
        {
            return Ok(None);
        }
        Ok(Some(SourceStamp::from_metadata(&source)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to, cleanup, expected, keep_source);
        Ok(None)
    }
}

fn symlink_has_target(path: &Path, target: &Path) -> bool {
    fs::read_link(path).is_ok_and(|existing| existing.as_os_str() == target.as_os_str())
}

enum Replacement {
    Publish,
    Reuse(Commit, ReusedDestination),
    Refuse,
}

#[derive(Debug)]
enum ReusedDestination {
    HardLink,
    Symlink { target: PathBuf, stamp: SourceStamp },
}

impl ReusedDestination {
    fn still_valid(
        &self,
        from: &Path,
        to: &Path,
        cleanup: &CleanupEntries,
        commit: Commit,
    ) -> io::Result<bool> {
        match self {
            Self::HardLink => Ok(existing_move_link(from, to, cleanup, None, false)?
                .is_some_and(|source| may_remove_source(false, commit, source, None))),
            Self::Symlink { target, stamp } => Ok(SourceStamp::of(to)? == *stamp
                && symlink_has_target(from, target)
                && symlink_has_target(to, target)
                && symlink_survives_cleanup(to, cleanup)?),
        }
    }
}

/// An interrupted move can leave two separate symlinks with the same target text.
fn move_symlink_replacement(
    from: &Path,
    to: &Path,
    target: &Path,
    same_file: bool,
    cleanup: &CleanupEntries,
    keep_source: bool,
) -> io::Result<Replacement> {
    let ordinary = if same_file {
        Replacement::Refuse
    } else {
        Replacement::Publish
    };
    if !symlink_has_target(to, target) {
        if fs::symlink_metadata(to)?.is_symlink() && destination_depends_on_source(from, to, true)?
        {
            return Err(io::Error::other(
                "kept the source: the destination symlink depends on it",
            ));
        }
        return Ok(ordinary);
    }
    use std::os::unix::fs::MetadataExt;

    let (source, destination) = (fs::symlink_metadata(from)?, fs::symlink_metadata(to)?);
    if !source.is_symlink() || !destination.is_symlink() {
        return Ok(Replacement::Refuse);
    }
    if source.dev() != destination.dev() {
        return Ok(ordinary);
    }
    if !symlink_has_target(from, target)
        || !symlink_survives_cleanup(to, cleanup)?
        || if keep_source {
            destination_depends_on_source(from, to, true)?
        } else {
            !cleanup.parent_matches(from)?
        }
    {
        return Ok(Replacement::Refuse);
    }
    Ok(Replacement::Reuse(
        Commit::Copied(SourceStamp::from_metadata(&source)),
        ReusedDestination::Symlink {
            target: target.to_path_buf(),
            stamp: SourceStamp::from_metadata(&destination),
        },
    ))
}

fn symlink_survives_cleanup(path: &Path, cleanup: &CleanupEntries) -> io::Result<bool> {
    Ok(!cleanup.affects_path(path, true)?)
}

fn destination_depends_on_source(from: &Path, to: &Path, follow_leaf: bool) -> io::Result<bool> {
    // Following both links may have failed because the source symlink itself is dangling.
    let mut source_entry = CleanupEntries::default();
    source_entry.insert(from, entry_id(&fs::symlink_metadata(from)?));
    source_entry.affects_path(to, follow_leaf)
}

#[derive(Default)]
struct PlannedNames {
    by_name: BTreeMap<std::ffi::OsString, EntryId>,
    by_inode: std::sync::OnceLock<BTreeMap<EntryId, BTreeSet<std::ffi::OsString>>>,
}

/// The directory entries the planner may remove, keyed by physical parent directory.
#[derive(Default)]
struct CleanupEntries {
    names: BTreeMap<EntryId, PlannedNames>,
    parents: BTreeMap<PathBuf, Option<EntryId>>,
    unidentified: bool,
    #[cfg(all(unix, test))]
    sibling_probes: std::sync::atomic::AtomicUsize,
}

fn entry_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

impl CleanupEntries {
    fn insert(&mut self, path: &Path, inode: Option<EntryId>) {
        let parent = self
            .parents
            .entry(entry_parent(path).to_path_buf())
            .or_insert_with_key(|path| fs::metadata(path).ok().as_ref().and_then(entry_id));
        if let (Some(parent), Some(name), Some(inode)) = (*parent, path.file_name(), inode) {
            let names = self.names.entry(parent).or_default();
            names.by_name.insert(name.to_owned(), inode);
        } else {
            self.unidentified = true;
        }
    }

    fn remove(&mut self, path: &Path) {
        if let Some(parent) = self.parents.get(entry_parent(path)).copied().flatten()
            && let Some(names) = self.names.get_mut(&parent)
            && let Some(name) = path.file_name()
            && let Some(inode) = names.by_name.remove(name)
            && let Some(index) = names.by_inode.get_mut()
            && let Some(siblings) = index.get_mut(&inode)
        {
            siblings.remove(name);
        }
    }

    fn entry_matches(&self, path: &Path) -> io::Result<bool> {
        let parent = self.parents.get(entry_parent(path)).copied().flatten();
        let expected = parent
            .and_then(|id| self.names.get(&id))
            .and_then(|names| names.by_name.get(path.file_name()?));
        Ok(expected.is_some()
            && self.parent_matches(path)?
            && entry_id(&fs::symlink_metadata(path)?).as_ref() == expected)
    }

    fn parent_matches(&self, path: &Path) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;

        let parent = entry_parent(path);
        let live = fs::metadata(parent)?;
        Ok(self.parents.get(parent).copied().flatten() == Some((live.dev(), live.ino())))
    }

    fn contains(&self, path: &Path, entry: &fs::Metadata) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;

        let Some(name) = path.file_name() else {
            return Ok(false);
        };
        let parent = entry_parent(path);
        let metadata = fs::metadata(parent)?;
        let Some(names) = self.names.get(&(metadata.dev(), metadata.ino())) else {
            return Ok(false);
        };
        let inode = (entry.dev(), entry.ino());
        if names.by_name.get(name) == Some(&inode) {
            return Ok(true);
        }

        // Two spellings in the same directory may refer to one entry. Check that the
        // candidate and the planned names appear as distinct entries in the listing.
        let by_inode = names.by_inode.get_or_init(|| {
            let mut index = BTreeMap::<_, BTreeSet<_>>::new();
            for (name, &id) in &names.by_name {
                index.entry(id).or_default().insert(name.clone());
            }
            index
        });
        let Some(candidates) = by_inode.get(&inode) else {
            return Ok(false);
        };
        let mut remaining = BTreeSet::new();
        for planned in candidates {
            #[cfg(test)]
            self.sibling_probes.fetch_add(1, Ordering::Relaxed);
            match fs::symlink_metadata(parent.join(planned)) {
                Ok(meta) if (meta.dev(), meta.ino()) == inode => {
                    remaining.insert(planned);
                }
                Ok(_) => (),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => return Err(err),
            }
        }
        if remaining.is_empty() {
            return Ok(false);
        }
        let mut found = false;
        for entry in fs::read_dir(parent)? {
            let entry = entry?.file_name();
            found |= entry == name;
            remaining.remove(&entry);
            if found && remaining.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn affects_path(&self, path: &Path, follow_leaf: bool) -> io::Result<bool> {
        if self.unidentified {
            return Ok(true);
        }
        let path = std::path::absolute(path)?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("destination has no file name"))?;
        let mut resolved = PathBuf::new();
        // Linux name lookup permits at most 40 symlink expansions across the entire path.
        let mut links_left = 40;
        match path_uses_cleanup(entry_parent(&path), &mut resolved, self, &mut links_left)? {
            PathCheck::Cleanup => return Ok(true),
            PathCheck::Unavailable(err) => return Err(err),
            PathCheck::Resolved => (),
        }
        let leaf = resolved.join(name);
        let metadata = fs::symlink_metadata(&leaf)?;
        if self.contains(&leaf, &metadata)? {
            return Ok(true);
        }
        if !follow_leaf || !metadata.is_symlink() {
            return Ok(false);
        }

        // The leaf itself is safe. Check the reachable target prefix even if a later
        // component cannot be resolved, since the prefix may name a cleanup entry.
        let target = fs::read_link(&leaf)?;
        let Some(mut links_left) = links_left.checked_sub(1) else {
            return Ok(false);
        };
        Ok(matches!(
            path_uses_cleanup(&target, &mut resolved, self, &mut links_left)?,
            PathCheck::Cleanup
        ))
    }
}

enum PathCheck {
    Resolved,
    Cleanup,
    Unavailable(io::Error),
}

/// Follow each path component in order, including links used as directories.
fn path_uses_cleanup(
    path: &Path,
    resolved: &mut PathBuf,
    cleanup: &CleanupEntries,
    links_left: &mut u8,
) -> io::Result<PathCheck> {
    use std::path::Component;

    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::RootDir | Component::Prefix(_) => resolved.push(component.as_os_str()),
            Component::CurDir => (),
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                let metadata = match fs::symlink_metadata(resolved.as_path()) {
                    Ok(metadata) => metadata,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::NotADirectory
                                | io::ErrorKind::PermissionDenied
                        ) || matches!(
                            err.raw_os_error(),
                            Some(libc::ELOOP | libc::ENAMETOOLONG)
                        ) =>
                    {
                        return Ok(PathCheck::Unavailable(err));
                    }
                    Err(err) => return Err(err),
                };
                if cleanup.contains(resolved, &metadata)? {
                    return Ok(PathCheck::Cleanup);
                }
                let is_dir = if metadata.is_symlink() {
                    let Some(left) = links_left.checked_sub(1) else {
                        return Ok(PathCheck::Unavailable(io::Error::from_raw_os_error(
                            libc::ELOOP,
                        )));
                    };
                    *links_left = left;
                    let target = fs::read_link(resolved.as_path())?;
                    resolved.pop();
                    match path_uses_cleanup(&target, resolved, cleanup, links_left)? {
                        PathCheck::Resolved => {
                            components.peek().is_none()
                                || fs::symlink_metadata(resolved.as_path())?.is_dir()
                        }
                        stop => return Ok(stop),
                    }
                } else {
                    metadata.is_dir()
                };
                if !is_dir && components.peek().is_some() {
                    return Ok(PathCheck::Unavailable(io::Error::from(
                        io::ErrorKind::NotADirectory,
                    )));
                }
            }
        }
    }
    Ok(PathCheck::Resolved)
}

/// The checkpoint of a file being copied. The copy removes it however it ends, so it only lasts
/// if the process ends first or storage is disconnected.
struct SavedCopy {
    checkpoint: Checkpoint,
    /// The partial file, whose lock tells that the copy is running
    file: Arc<LockedCopy>,
    /// The source as it was before it was read
    source: fs::Metadata,
    /// Bytes of the partial file saved to storage
    synced: u64,
}

impl SavedCopy {
    /// Save the first `offset` bytes of the partial file and record them. A record that cannot
    /// be kept only means that less of the copy can be reused.
    async fn confirm(&mut self, offset: u64) -> io::Result<()> {
        let file = Arc::clone(&self.file);
        let mut checkpoint = self.checkpoint.clone();
        let (checkpoint, synced) = compio::runtime::spawn_blocking(move || {
            let synced = file.sync_all();
            if synced.is_ok()
                && let Err(err) = checkpoint.record_saved(&file, offset)
            {
                log::warn!("failed to record the copy: {err}");
            }
            (checkpoint, synced)
        })
        .await
        .map_err(|_| io::Error::other("saving the copy stopped"))?;
        self.checkpoint = checkpoint;
        synced?;
        self.synced = offset;
        Ok(())
    }

    /// Give the complete partial file the destination's name.
    async fn publish(&mut self) -> io::Result<()> {
        let len = self.file.metadata()?.len();
        self.confirm(len).await?;
        let (checkpoint, file) = (self.checkpoint.clone(), Arc::clone(&self.file));
        let source = self.source.clone();
        compio::runtime::spawn_blocking(move || {
            checkpoint.publish()?;
            // The copy is in place. What is left of the checkpoint is offered to the user.
            if let Err(err) = checkpoint.settle(&file, &source) {
                log::warn!("failed to finish the copy: {err}");
            }
            Ok(())
        })
        .await
        .map_err(|_| io::Error::other("publishing the copy stopped"))?
    }

    /// Remove the partial file and the record. Fails with where something may be left.
    fn discard(&self) -> Result<(), PathBuf> {
        match self.checkpoint.discard() {
            Ok(None) => Ok(()),
            Ok(Some(left)) => Err(left),
            Err(err) => {
                log::warn!("failed to remove a partial copy: {err}");
                Err(self.checkpoint.partial().to_path_buf())
            }
        }
    }
}

/// What continuing an interrupted copy found for one of its files.
enum Rechecked {
    /// Its copy is in place
    Done,
    /// It is to be written, `true` over a copy of an earlier run
    Write(bool),
    /// Nothing is known of what is there, as in any new copy
    Ask,
}

/// Whether a copy of `items` can be run again from a record of them.
fn repeatable(items: &[(PathBuf, PathBuf)]) -> bool {
    !items.is_empty()
        && items.iter().all(|(from, to)| {
            // Walking a source again would find what was copied into it
            from.is_absolute() && to.is_absolute() && !to.starts_with(from)
        })
}

/// Whether a copy of `items` is recorded from its start, for continuing it if the process ends.
fn recordable(items: &[(PathBuf, PathBuf)]) -> bool {
    #[cfg(feature = "gvfs")]
    if items
        .iter()
        .any(|(from, to)| is_gvfs_fuse_path(from) || is_gvfs_fuse_path(to))
    {
        return false;
    }
    repeatable(items)
}

/// What a copy used when it started, to tell whether that went away.
#[derive(Default)]
struct Storage {
    /// Sources and destination folders with their devices
    places: Vec<(PathBuf, u64)>,
    /// The mount points among or above them
    mounts: Vec<PathBuf>,
}

impl Storage {
    fn of(items: &[(PathBuf, PathBuf)]) -> Self {
        let paths: BTreeSet<&Path> = items
            .iter()
            .flat_map(|(from, to)| [Some(from.as_path()), to.parent()])
            .flatten()
            .collect();
        let places: Vec<_> = paths
            .into_iter()
            .filter_map(|path| {
                let device = device_of(&fs::metadata(path).ok()?)?;
                Some((path.to_path_buf(), device))
            })
            .collect();
        // One lookup for each device is enough
        let mounts: BTreeSet<_> = places
            .iter()
            .map(|(path, device)| (*device, path))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .filter_map(|path| destination::mount_root(path))
            .collect();
        Self {
            places,
            mounts: mounts.into_iter().collect(),
        }
    }

    /// Whether any of it is gone or is now on another device, as after unmounting.
    fn gone(&self) -> bool {
        self.places.iter().any(|(path, device)| {
            fs::metadata(path).map_or(true, |there| device_of(&there) != Some(*device))
        })
    }
}

/// Identifier of the device holding `meta`, where the platform exposes one.
fn device_of(meta: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.dev())
}

/// Device that would hold `path` once created: the one of its nearest existing ancestor.
///
pub(super) fn destination_device(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|ancestor| fs::metadata(ancestor.join(".")).ok())
        .and_then(|meta| device_of(&meta))
}

/// FAT cannot hard link. Check the directory that would have held the link, since a
/// recursive merge can reach a mount below the destination chosen for the batch.
fn is_fat_directory(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::statfs(path).is_ok_and(|stat| stat.f_type == libc::MSDOS_SUPER_MAGIC)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

pub enum Method {
    Copy,
    Move { cross_device_copy: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OpFlow {
    Continue,
    Skip,
    Cancelled,
}

struct OpResult {
    flow: OpFlow,
    sync_file: Option<compio::fs::File>,
}

impl OpResult {
    const fn continue_with(file: Option<compio::fs::File>) -> Self {
        Self {
            flow: OpFlow::Continue,
            sync_file: file,
        }
    }

    const fn skip() -> Self {
        Self {
            flow: OpFlow::Skip,
            sync_file: None,
        }
    }

    const fn cancelled() -> Self {
        Self {
            flow: OpFlow::Cancelled,
            sync_file: None,
        }
    }
}

pub struct Context {
    buf: Vec<u8>,
    controller: Controller,
    on_progress: Box<dyn OnProgress>,
    on_replace: Box<ReplaceHandler>,
    pub(crate) op_sel: OperationSelection,
    replace_result_opt: Option<ReplaceResult>,
    /// The conflicts not yet answered, among them the one of the question being asked.
    remaining_conflicts: usize,
    /// What has been done of the whole operation, and what it amounts to.
    totals: Totals,
    /// Items already moved by renaming, which count as done files without a known size.
    renamed: u64,
    /// Whether this is a move, which has to tell when it cannot know about the destination.
    moving: bool,
    copy_across_mounts: bool,
    cleanup_entries: Arc<CleanupEntries>,
    has_reused_destination: bool,
    /// Planned targets of a copy, including when it is resumed. "Keep both" reserves these
    /// names for their original items.
    reserved: HashSet<PathBuf>,
    /// The move's top-level destinations, including entries already delivered by quick rename.
    move_destinations: Option<MoveDestinations>,
    /// Whether each copy is read back against its source before it counts.
    verify: bool,
    /// Where the checkpoints of copies are kept, if they are to be recoverable.
    recovery: Option<PathBuf>,
    /// The record of a copy of several files, kept so that it can be continued.
    tree: Option<TreeRecord>,
    /// Set while continuing an interrupted copy: the large files it was in the middle of.
    resuming: Option<Vec<Checkpoint>>,
    /// The name planned for the current file, which a conflict may change. `None` once what is
    /// under the name is not to be recorded.
    planned: Option<PathBuf>,
    /// What the copy used when it started.
    storage: Storage,
    /// Whether a step failed because storage was disconnected.
    lost: Cell<bool>,
    /// New names written and not known to be saved: source, planned and chosen destination, and
    /// whether a checkpoint held the name.
    unsaved: Vec<(PathBuf, PathBuf, PathBuf, bool)>,
    /// What the current write left, which tells what may be removed if it fails.
    written: Written,
    /// What to tell with the failure of the current step.
    note: Option<Note>,
    /// Whether the name chosen for the current file was taken after it was checked.
    name_taken: bool,
    /// Whether the user chose to keep both for the current file, under whatever name is free.
    keeping_both: bool,
    /// What retrying does with the file that a disconnection cut off.
    cut_off: Option<String>,
    /// Whether the checkpoint of a file was kept for continuing it.
    kept_file: bool,
    /// Files, folders and links to be done.
    total_ops: usize,
    #[cfg(test)]
    reverse_walk: Option<bool>,
    /// Fail copies with an I/O error once this many bytes were written.
    #[cfg(test)]
    fail_copy_after: Option<u64>,
    /// Fail every save of the destination to storage.
    #[cfg(test)]
    fail_sync: bool,
    /// Bypass hard links and make the first native write fall back to GIO.
    #[cfg(all(test, feature = "gvfs"))]
    pub(crate) force_gio_copy: bool,
    /// Runs between stamping the source and linking it or reading its target.
    #[cfg(test)]
    between_source_stamp_and_link: Option<Box<dyn FnOnce()>>,
    /// Simulates a hard-link request that gets an error before creating the entry.
    #[cfg(test)]
    pub(super) before_hard_link: Option<HardLinkFault>,
    #[cfg(test)]
    pub(super) fat_directory: Option<DirectoryProbe>,
    /// Runs once a move has made a link, before the link counts as committed.
    #[cfg(test)]
    pub(super) after_link: Option<Box<dyn Fn()>>,
    /// Runs after selecting the staging path and before opening either file.
    #[cfg(test)]
    before_copy_open: Option<PathHook>,
    /// Fail the next native creation of a destination as storage that does not support it.
    #[cfg(all(test, feature = "gvfs"))]
    refuse_create: bool,
    /// Runs on the GIO worker before starting the asynchronous copy.
    #[cfg(all(test, feature = "gvfs"))]
    pub(crate) before_gio_start: Option<GioStartHook>,
    /// Fail GIO copies with this error once they are done.
    #[cfg(all(test, feature = "gvfs"))]
    pub(crate) gio_error: Option<gio::IOErrorEnum>,
}

#[cfg(test)]
type HardLinkFault = Box<dyn FnOnce(&Path) -> io::Result<()>>;
#[cfg(test)]
type DirectoryProbe = Box<dyn FnOnce(&Path) -> bool>;
#[cfg(test)]
type PathHook = Box<dyn FnOnce(&Path)>;
#[cfg(all(test, feature = "gvfs"))]
type GioStartHook = Box<dyn FnOnce(&gio::Cancellable) + Send>;

pub trait OnProgress: Fn(&Op, &Progress) + 'static {}
impl<F> OnProgress for F where F: Fn(&Op, &Progress) + 'static {}

pub trait OnReplace:
    for<'a> Fn(&'a Op, usize) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>> + 'static
{
}
impl<F> OnReplace for F where
    F: for<'a> Fn(&'a Op, usize) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>> + 'static
{
}

type ReplaceHandler = dyn for<'a> Fn(
    &'a Op,
    usize,
    Option<fs::Metadata>,
) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>>;

impl Context {
    pub fn new(controller: Controller) -> Self {
        Self {
            // 128K is the optimal upper size of a buffer.
            buf: vec![0u8; 128 * 1024],
            controller,
            on_progress: Box::new(|_op, _progress| {}),
            on_replace: Box::new(|_op, _count, _metadata| {
                Box::pin(async { ReplaceResult::Cancel })
            }),
            op_sel: OperationSelection::default(),
            replace_result_opt: None,
            remaining_conflicts: 0,
            totals: Totals::default(),
            renamed: 0,
            moving: false,
            copy_across_mounts: false,
            cleanup_entries: Arc::default(),
            has_reused_destination: false,
            reserved: HashSet::new(),
            move_destinations: None,
            verify: false,
            recovery: None,
            tree: None,
            resuming: None,
            planned: None,
            storage: Storage::default(),
            lost: Cell::new(false),
            unsaved: Vec::new(),
            written: Written::Nothing,
            note: None,
            name_taken: false,
            keeping_both: false,
            cut_off: None,
            kept_file: false,
            total_ops: 0,
            #[cfg(test)]
            reverse_walk: None,
            #[cfg(test)]
            fail_copy_after: None,
            #[cfg(test)]
            fail_sync: false,
            #[cfg(all(test, feature = "gvfs"))]
            force_gio_copy: false,
            #[cfg(test)]
            between_source_stamp_and_link: None,
            #[cfg(test)]
            before_hard_link: None,
            #[cfg(test)]
            fat_directory: None,
            #[cfg(test)]
            after_link: None,
            #[cfg(test)]
            before_copy_open: None,
            #[cfg(all(test, feature = "gvfs"))]
            refuse_create: false,
            #[cfg(all(test, feature = "gvfs"))]
            gio_error: None,
            #[cfg(all(test, feature = "gvfs"))]
            before_gio_start: None,
        }
    }

    pub async fn recursive_copy_or_move(
        &mut self,
        from_to_pairs: impl IntoIterator<Item = (PathBuf, PathBuf)>,
        method: Method,
    ) -> Result<OpFlow, OperationError> {
        let items: Vec<_> = from_to_pairs
            .into_iter()
            .filter(|(from, to)| from != to)
            .collect();
        self.moving = matches!(method, Method::Move { .. });
        self.copy_across_mounts = matches!(
            method,
            Method::Move {
                cross_device_copy: true
            }
        );
        if self.moving {
            if self.move_destinations.is_none() {
                let mut destinations = MoveDestinations::default();
                for (_, to) in &items {
                    destinations.reserve(to);
                }
                self.move_destinations = Some(destinations);
            }
        } else {
            self.reserved = items.iter().map(|(_, to)| to.clone()).collect();
        }
        if self.retryable() {
            self.storage = Storage::of(&items);
        }
        let result = self.walk_and_run(&items, method).await;
        self.move_destinations = None;
        // Storage that went away leaves the copy to be retried once it is back
        let retry = result.is_err()
            && self.retryable()
            && !self.controller.is_cancelled()
            && (self.lost.get() || self.storage.gone());
        if retry {
            self.record_for_retry(items).await;
        }
        let mut kept = retry && self.kept_file;
        // A copy that ends was not interrupted, but a continued one stays so until it is done
        if let Some(tree) = self.tree.take() {
            if retry || (self.resuming.is_some() && !matches!(result, Ok(OpFlow::Continue))) {
                kept = retry;
            } else if let Err(err) = tree.remove() {
                log::warn!("failed to remove the record of a copy: {err}");
            }
        }
        match result {
            Err(error) if kept => {
                let mut message = fl!("copy-kept-for-retry", error = error.to_string());
                if let Some(cut_off) = &self.cut_off {
                    message = format!("{message}\n{cut_off}");
                }
                Err(OperationError::from_err(message, &self.controller))
            }
            result => result,
        }
    }

    /// Whether this is a copy that keeps what is needed to continue it.
    fn retryable(&self) -> bool {
        self.recovery.is_some() && !self.moving
    }

    /// Note whether `error` is of storage that was disconnected, which keeps the copy.
    fn interrupts(&self, error: &(dyn Error + 'static)) -> bool {
        let interrupts = self.retryable()
            && !self.controller.is_cancelled()
            && (lost_connection(error) || self.storage.gone());
        if interrupts {
            self.lost.set(true);
        }
        interrupts
    }

    /// Make sure that a disconnected copy of `items` is recorded, and which of the files it
    /// wrote may be incomplete.
    async fn record_for_retry(&mut self, items: Vec<(PathBuf, PathBuf)>) {
        // The checkpoint of a single file is all that is needed to continue it
        if self.tree.is_none()
            && !(self.kept_file && self.total_ops == 1)
            && repeatable(&items)
            && let Some(store) = self.recovery.clone()
        {
            self.tree = self.record(store, items).await;
        }
        if let Some(tree) = &mut self.tree {
            for (from, planned, to, held) in &self.unsaved {
                if *held {
                    tree.holding(from, planned, to);
                } else {
                    tree.writing(from, planned, to);
                }
            }
        }
    }

    /// Start the record of a copy of `items`.
    async fn record(&self, store: PathBuf, items: Vec<(PathBuf, PathBuf)>) -> Option<TreeRecord> {
        let (verify, mounts) = (self.verify, self.storage.mounts.clone());
        compio::runtime::spawn_blocking(move || {
            let mut tree = TreeRecord::create(&store, &items, verify)
                .inspect_err(|err| log::warn!("copying without a record: {err}"))
                .ok()?;
            for mount in &mounts {
                tree.mounted(mount);
            }
            Some(tree)
        })
        .await
        .ok()
        .flatten()
    }

    async fn walk_and_run(
        &mut self,
        items: &[(PathBuf, PathBuf)],
        method: Method,
    ) -> Result<OpFlow, OperationError> {
        let mut ops = Vec::new();
        let mut cleanup_entries = CleanupEntries::default();
        let mut dirty_fds = Vec::new();
        let mut dirty_dirs = HashSet::new();
        let mut total_bytes = Some(0u64);
        for (item, (from_parent, to_parent)) in items.iter().cloned().enumerate() {
            self.controller
                .check()
                .await
                .map_err(|s| OperationError::from_state(s, &self.controller))?;

            let mut destination_device_id = None;
            let mut entries = Vec::new();
            let mut spans_devices = false;
            let mut spans_mounts = false;
            let walk = WalkDir::new(&from_parent).follow_root_links(false);
            #[cfg(test)]
            let walk = if let Some(reverse) = self.reverse_walk {
                walk.sort_by(move |a, b| {
                    let order = a.file_name().cmp(b.file_name());
                    if reverse { order.reverse() } else { order }
                })
            } else {
                walk
            };
            for entry in walk {
                self.controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &self.controller))?;

                let entry = entry.map_err(|err| {
                    if let Some(cause) = err.io_error() {
                        self.interrupts(cause);
                    }
                    OperationError::from_err(
                        format!(
                            "failed to walk directory {}: {}",
                            from_parent.display(),
                            err
                        ),
                        &self.controller,
                    )
                })?;
                let metadata = entry.metadata().ok();
                let (from, file_type) = (entry.path(), entry.file_type());
                let to = if from == from_parent {
                    if self.copy_across_mounts {
                        destination_device_id =
                            destination_device(write_directory(&to_parent, file_type.is_dir()));
                    }
                    to_parent.clone()
                } else {
                    let relative = from.strip_prefix(&from_parent).map_err(|err| {
                        OperationError::from_err(
                            format!(
                                "failed to remove prefix {} from {}: {err}",
                                from_parent.display(),
                                from.display()
                            ),
                            &self.controller,
                        )
                    })?;
                    to_parent.join(relative)
                };
                // Any entry on another device or mount, including a mount inside the source,
                // makes the whole item a copy that leaves the source untouched.
                if self.copy_across_mounts {
                    let mounts = cfg!(target_os = "linux") && !spans_devices && !spans_mounts;
                    match placement(
                        from,
                        metadata.as_ref(),
                        destination_device_id,
                        write_directory(&to, file_type.is_dir()),
                        mounts,
                    ) {
                        Placement::OtherDevice => spans_devices = true,
                        // A mount that cannot be told apart is taken as another one.
                        Placement::OtherMount | Placement::Unknown if mounts => spans_mounts = true,
                        _ => {}
                    }
                }
                // A file whose size cannot be read leaves the total unknown.
                let bytes = if entry.file_type().is_file() {
                    let len = metadata.as_ref().map(fs::Metadata::len);
                    match (&mut total_bytes, len) {
                        (Some(total), Some(len)) => *total = total.saturating_add(len),
                        _ => total_bytes = None,
                    }
                    len.unwrap_or(0)
                } else {
                    0
                };
                entries.push((
                    file_type,
                    entry.into_path(),
                    to,
                    bytes,
                    metadata.as_ref().and_then(entry_id),
                ));
            }

            // Shared by the item's operations: its source tree must be left untouched.
            let keep_source = Rc::new(Cell::new(spans_devices || spans_mounts));
            let move_conflicts = self.moving && !spans_devices;
            for (file_type, from, to, bytes, inode) in entries {
                let kind = if file_type.is_dir() {
                    OpKind::Mkdir
                } else if file_type.is_file() {
                    match method {
                        Method::Copy => OpKind::Copy,
                        Method::Move { .. } if spans_devices => OpKind::Copy,
                        Method::Move { cross_device_copy } => OpKind::Move { cross_device_copy },
                    }
                } else if file_type.is_symlink() {
                    let target = fs::read_link(&from).map_err(|err| {
                        OperationError::from_err(
                            format!("failed to read link {}: {}", from_parent.display(), err),
                            &self.controller,
                        )
                    })?;
                    OpKind::Symlink {
                        target,
                        move_conflicts,
                    }
                } else {
                    //TODO: present dialog and allow continue
                    return Err(OperationError::from_err(
                        format!("{} is not a known file type", from.display()),
                        &self.controller,
                    ));
                };
                let op = Op {
                    kind,
                    from,
                    to,
                    skipped: Rc::new(Skip {
                        normal: Cell::new(false),
                        cleanup: Cell::new(false),
                        keep_source: keep_source.clone(),
                        commit: Cell::default(),
                        source_id: inode,
                        reused: OnceCell::new(),
                        verified_at: OnceCell::new(),
                        relocated_to: OnceCell::new(),
                        counted: Cell::new(false),
                    }),
                    is_cleanup: false,
                    bytes,
                    planned_link: None,
                };
                if !self.moving
                    && let Some(parent) = op.to.parent()
                {
                    dirty_dirs.insert(parent.to_path_buf());
                }
                ops.push((item, op));
            }

            self.op_sel.ignored.push(from_parent);
        }

        self.has_reused_destination = false;
        // Cleanup normally follows all destination writes. Reusing a source path
        // requires publishing, saving and removing that source first.
        let mut pending_sources = HashMap::new();
        let early_cleanup = if self.moving {
            pending_sources.extend(ops.iter().map(|(_, op)| {
                let kind = if matches!(op.kind, OpKind::Mkdir) {
                    MoveSource::Directory
                } else {
                    MoveSource::Other
                };
                (op.from.clone(), kind)
            }));
            stage_ancestor_moves(
                &mut ops,
                items,
                self.move_destinations.as_mut().expect("move destinations"),
                &self.controller,
            )
            .await?;
            let cleanup: Vec<_> = ops
                .iter()
                .rev()
                .filter(|(_, op)| !op.skipped.keep_source.get())
                .filter_map(|(item, op)| {
                    let cleanup = op.move_cleanup_op()?;
                    cleanup_entries.insert(&cleanup.from, cleanup.skipped.source_id);
                    Some((*item, cleanup))
                })
                .collect();
            ops.extend(cleanup);
            order_move_dependencies(&mut ops, &pending_sources)
                .map_err(|err| OperationError::from_err(err, &self.controller))?
        } else {
            HashSet::new()
        };
        self.cleanup_entries = Arc::new(cleanup_entries);

        // A single file has its own checkpoint, if it is large enough to need one
        if let Some(store) = self.recovery.clone()
            && self.tree.is_none()
            && !self.moving
            && ops.len() > 1
            && recordable(items)
        {
            self.tree = self.record(store, items.to_vec()).await;
        }

        // Count potential conflicts (files that would need replacement)
        self.remaining_conflicts = 0;
        for (_, op) in &mut ops {
            if !matches!(
                op.kind,
                OpKind::Copy | OpKind::Move { .. } | OpKind::Symlink { .. }
            ) {
                continue;
            }
            let occupied = if self.moving {
                self.check_move().await?;
                let metadata = op.conflict().await?;
                if matches!(op.kind, OpKind::Move { .. })
                    && let Some(id) = metadata.as_ref().and_then(regular_entry_id)
                    && Some(id) == op.skipped.source_id
                {
                    op.planned_link = Some((op.to.clone(), id));
                }
                metadata.is_some()
            } else {
                op.conflict().await?.is_some()
            };
            // What an interrupted run recorded is rechecked rather than asked about.
            if occupied
                && !self
                    .tree
                    .as_ref()
                    .is_some_and(|tree| tree.journal.entry(&op.from, &op.to).is_some())
            {
                self.remaining_conflicts += 1;
                op.skipped.counted.set(true);
            }
        }

        self.totals = Totals {
            bytes_done: 0,
            files_done: self.renamed,
            bytes: total_bytes.filter(|_| self.renamed == 0),
            files: self.renamed + ops.iter().filter(|(_, op)| op.counts_as_file()).count() as u64,
        };

        let total_ops = ops.len();
        self.total_ops = total_ops;
        let mut redirected = BTreeMap::new();
        let mut directory_cleanups = HashMap::new();
        let mut merged_dirs = HashMap::<usize, Vec<PathBuf>>::new();
        // A mkdir before a matching rmdir keeps that directory. Once the item's
        // destination is settled, even a sibling visited before the mkdir can rely on it.
        if self.moving {
            for (item, op) in ops.iter().rev() {
                match op.kind {
                    OpKind::Rmdir => {
                        directory_cleanups.insert(op.from.clone(), Rc::clone(&op.skipped));
                    }
                    OpKind::Mkdir if directory_cleanups.contains_key(&op.to) => {
                        merged_dirs.entry(*item).or_default().push(op.to.clone());
                    }
                    _ => (),
                }
            }
        }
        let mut retain_directory = |dir: &Path, entries: &mut Arc<CleanupEntries>| {
            if let Some(skipped) = directory_cleanups.remove(dir) {
                skipped.cleanup.set(true);
                Arc::get_mut(entries)
                    .expect("the filesystem checks have completed")
                    .remove(dir);
            }
        };
        let mut remaining_items = items.len();
        for (current_ops, (item, mut op)) in ops.into_iter().enumerate() {
            self.controller
                .check()
                .await
                .map_err(|s| OperationError::from_state(s, &self.controller))?;

            let (from_root, to_root) = &items[item];
            let is_root = op.from == *from_root;
            if let Some(destinations) = &mut self.move_destinations {
                if is_root && !op.is_cleanup {
                    if let Some(to) = destinations
                        .redirect(from_root, to_root, &self.controller)
                        .await?
                    {
                        redirected.insert(item, to);
                    } else if let Some(dirs) = merged_dirs.remove(&item) {
                        for dir in dirs {
                            retain_directory(&dir, &mut self.cleanup_entries);
                        }
                    }
                }
                if let Some(to) = redirected.get(&item) {
                    if matches!(op.kind, OpKind::PublishStaged) {
                        op.from = to.join(
                            op.from
                                .strip_prefix(to_root)
                                .expect("staged under item root"),
                        );
                    }
                    let relative = op
                        .to
                        .strip_prefix(to_root)
                        .expect("destination under item root");
                    op.to = if relative.as_os_str().is_empty() {
                        to.clone()
                    } else {
                        to.join(relative)
                    };
                }
                if !op.is_cleanup
                    && let Some(parent) = op.to.parent()
                {
                    dirty_dirs.insert(parent.to_owned());
                }
            }
            let protected = if op.is_cleanup || pending_sources.is_empty() {
                None
            } else {
                blocking_sources(&pending_sources, &op).last()
            };
            if early_cleanup.contains(&op.to) && !pending_sources.contains_key(&op.to) {
                // Only a successful scheduled removal clears this name from pending_sources.
                op.planned_link = None;
            }
            let progress = Progress {
                current_ops,
                total_ops,
                current_bytes: 0,
                total_bytes: None,
                bytes_before: self.totals.bytes_done,
                item_bytes: op.bytes,
                all_bytes: self.totals.bytes,
                files_done: self.totals.files_done,
                total_files: self.totals.files,
            };
            (self.on_progress)(&op, &progress);
            if op.is_cleanup && !(dirty_fds.is_empty() && dirty_dirs.is_empty()) {
                self.sync(&mut dirty_fds, &mut dirty_dirs).await?;
                // Saving takes a while, and a cancel during it still keeps the source
                self.controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &self.controller))?;
            }
            let result = op.run(self, progress, protected).await.map_err(|err| {
                self.interrupts(err.as_ref());
                let error = match err.downcast_ref::<GioCopyError>() {
                    Some(GioCopyError::Controller(error)) => error.clone(),
                    #[cfg(feature = "gvfs")]
                    Some(GioCopyError::GLib(cause))
                        if cause.matches(gio::IOErrorEnum::NotSupported) =>
                    {
                        let path = op.to.display().to_string();
                        OperationError::from_err(
                            fl!("gio-copy-unsupported", path = path),
                            &self.controller,
                        )
                    }
                    _ => {
                        if let Some(Unconfirmed(cause)) = err.downcast_ref() {
                            self.unconfirmed(&op.to, cause, Some(&op.from))
                        } else {
                            let message = format!(
                                "failed to {:?} {} to {}: {}",
                                op.kind,
                                op.from.display(),
                                op.to.display(),
                                err
                            );
                            OperationError::from_err(message, &self.controller)
                        }
                    }
                };
                match self.note.take() {
                    Some(note) => with_note(error, note),
                    None => error,
                }
            })?;
            let OpResult { flow, sync_file } = result;
            if self.moving && (op.is_cleanup || flow == OpFlow::Skip) {
                Arc::get_mut(&mut self.cleanup_entries)
                    .expect("the filesystem checks have completed")
                    .remove(&op.from);
            }
            if flow == OpFlow::Skip
                && !op.is_cleanup
                && (protected.is_some()
                    || op.from.ancestors().any(|path| early_cleanup.contains(path)))
            {
                // A skipped entry stays pending, so later writes cannot overwrite it.
                for dir in op
                    .from
                    .ancestors()
                    .skip(1)
                    .take_while(|dir| dir.starts_with(from_root))
                {
                    retain_directory(dir, &mut self.cleanup_entries);
                }
            }
            if self.moving && flow == OpFlow::Continue {
                match op.kind {
                    OpKind::Mkdir => {
                        retain_directory(&op.to, &mut self.cleanup_entries);
                    }
                    OpKind::Remove | OpKind::Rmdir => {
                        pending_sources.remove(&op.from);
                    }
                    _ => {}
                }
            }
            if op.is_cleanup
                && flow == OpFlow::Continue
                && let Some(destinations) = &mut self.move_destinations
            {
                let to = op.skipped.relocated_to.get().unwrap_or(&op.to);
                destinations.record_completed(&op.from, to);
            }
            self.check_move().await?;

            if is_root && !op.is_cleanup {
                remaining_items -= 1;
                if remaining_items > 0
                    && flow == OpFlow::Continue
                    && let Some(destinations) = &mut self.move_destinations
                {
                    destinations.delivered(&op.to, &self.controller).await?;
                }
            }

            if let Some(file) = sync_file {
                dirty_fds.push((file, op.to.clone()));
                if dirty_fds.len() >= SYNC_BATCH {
                    self.flush(std::mem::take(&mut dirty_fds)).await?;
                    self.unsaved.clear();
                }
            }

            match flow {
                OpFlow::Continue | OpFlow::Skip => {
                    // A skipped file is as done as a copied one: there is nothing left to do
                    // for it, and the totals must add up in the end.
                    if op.counts_as_file() {
                        self.totals.files_done += 1;
                        self.totals.bytes_done = self.totals.bytes_done.saturating_add(op.bytes);
                        (self.on_progress)(
                            &op,
                            &Progress {
                                current_ops: current_ops + 1,
                                total_ops,
                                current_bytes: 0,
                                total_bytes: None,
                                bytes_before: self.totals.bytes_done,
                                item_bytes: 0,
                                all_bytes: self.totals.bytes,
                                files_done: self.totals.files_done,
                                total_files: self.totals.files,
                            },
                        );
                    }
                    // The from path is ignored in the operation selection if it is a top level item
                    if self.op_sel.ignored.contains(&op.from) {
                        self.op_sel.selected.push(op.to);
                    }
                }
                OpFlow::Cancelled => return Ok(OpFlow::Cancelled),
            }
        }

        self.sync(&mut dirty_fds, &mut dirty_dirs).await?;

        Ok(OpFlow::Continue)
    }

    fn unconfirmed(&self, to: &Path, cause: &str, from: Option<&Path>) -> OperationError {
        let last_completed = self
            .move_destinations
            .as_ref()
            .and_then(MoveDestinations::last_completed);
        destination::unconfirmed(to, cause, from, last_completed, &self.controller)
    }

    async fn sync(
        &self,
        dirty_fds: &mut Vec<(compio::fs::File, PathBuf)>,
        dirty_dirs: &mut HashSet<PathBuf>,
    ) -> Result<(), OperationError> {
        self.flush(std::mem::take(dirty_fds)).await?;
        let dirs: Vec<_> = dirty_dirs.drain().collect();
        for chunk in dirs.chunks(SYNC_BATCH) {
            let mut fds = Vec::with_capacity(chunk.len());
            for path in chunk {
                let dir = compio::fs::OpenOptions::new()
                    .read(true)
                    .open(path)
                    .await
                    .map_err(|err| {
                        self.interrupts(&err);
                        if self.moving && destination::unanswered(&err) {
                            return self.unconfirmed(path, &err.to_string(), None);
                        }
                        OperationError::from_err(
                            format!(
                                "failed to open parent directory to sync {}: {}",
                                path.display(),
                                err
                            ),
                            &self.controller,
                        )
                    })?;
                fds.push((dir, path.clone()));
            }
            self.flush(fds).await?;
        }
        Ok(())
    }

    async fn flush(&self, fds: Vec<(compio::fs::File, PathBuf)>) -> Result<(), OperationError> {
        #[cfg(test)]
        if self.fail_sync {
            return Err(OperationError::from_err(
                "injected failure",
                &self.controller,
            ));
        }
        #[cfg(test)]
        for (_, path) in &fds {
            if let Err(err) = destination::reach(Stage::Save, path) {
                self.interrupts(&err);
                return Err(OperationError::from_err(err, &self.controller));
            }
        }
        sync_to_disk(fds).await.map_err(|e| {
            for (err, _) in &e.0 {
                self.interrupts(err);
            }
            let unanswered = e.0.iter().find(|(err, _)| destination::unanswered(err));
            match unanswered {
                Some((err, path)) if self.moving => self.unconfirmed(path, &err.to_string(), None),
                _ => OperationError::from_err(e, &self.controller),
            }
        })
    }

    /// The error of a step that gives the destination its content or name.
    fn commit_error(&self, err: io::Error) -> Box<dyn Error> {
        if self.moving && destination::unanswered(&err) {
            Box::new(Unconfirmed(err.to_string()))
        } else {
            err.into()
        }
    }

    fn save_error(&self, path: &Path, err: io::Error) -> Box<dyn Error> {
        if self.moving && !destination::unanswered(&err) {
            Stage::Save.error(path, &err, &self.controller).into()
        } else {
            self.commit_error(err)
        }
    }

    /// Count `renamed` items, moved before the walk, in the files of the whole operation.
    /// The bytes of the operation are unknown then, as a rename tells no sizes.
    pub fn with_renamed(mut self, renamed: u64) -> Self {
        self.renamed = renamed;
        self
    }

    pub(super) fn with_move_destinations(mut self, destinations: MoveDestinations) -> Self {
        self.move_destinations = Some(destinations);
        self
    }

    /// Compare each copied file with its source. A difference fails the operation before the
    /// copy replaces anything, and so before any source of a move is removed. Files that a move
    /// renames or links are not copied, so there is nothing to compare.
    pub fn with_verify(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }

    /// Keep a checkpoint in `store` for every large file that is copied to a new name, so that
    /// it can be continued if the process ends first.
    pub(crate) fn with_recovery(mut self, store: Option<PathBuf>) -> Self {
        self.recovery = store;
        self
    }

    /// Continue the interrupted copy recorded in `tree`, whose items are then to be given to
    /// [`Self::recursive_copy_or_move`]. Files that are in place are not copied again.
    pub(crate) fn with_resumed(mut self, tree: TreeRecord) -> Self {
        let mut files = self
            .recovery
            .as_deref()
            .map(copy_checkpoint::saved)
            .unwrap_or_default();
        files.retain(|file| tree.journal.claims(file.source(), file.destination()));
        self.resuming = Some(files);
        self.tree = Some(tree);
        self
    }

    /// Look at what an interrupted run left for `op`, which may point it to the name that run
    /// chose.
    async fn recheck(
        &mut self,
        op: &mut Op,
        progress: &Progress,
    ) -> Result<Rechecked, Box<dyn Error>> {
        if self.name_taken {
            return Ok(Rechecked::Ask);
        }
        let (Some(tree), Some(planned), Some(_)) = (&self.tree, &self.planned, &self.resuming)
        else {
            return Ok(Rechecked::Ask);
        };
        let mut entry = tree.journal.entry(&op.from, planned).cloned();
        if let Some(entry) = &entry {
            op.to.clone_from(&entry.copy);
        }
        let verified = u64::from(self.verify && matches!(op.kind, OpKind::Copy));

        if let Some(files) = &mut self.resuming
            && let Some(at) = files
                .iter()
                .position(|file| file.source() == op.from && file.destination() == op.to)
        {
            let file = files.swap_remove(at);
            match self.continue_file(file, progress).await? {
                None => {
                    self.op_sel.verified += verified;
                    return Ok(Rechecked::Done);
                }
                // The checkpoint leaves the name empty while it copies, so what has content
                // there is another's
                Some(io::ErrorKind::AlreadyExists)
                    if fs::symlink_metadata(&op.to).is_ok_and(|there| there.len() > 0) =>
                {
                    entry = None;
                }
                Some(_) => {}
            }
        }

        let there = match fs::symlink_metadata(&op.to) {
            Ok(there) => there,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Rechecked::Write(false));
            }
            Err(err) => return Err(err.into()),
        };
        // A name held for a large file never had any of it
        let was_writing = entry
            .as_ref()
            .is_some_and(|entry| entry.done.is_none() && !entry.held);
        let content = match &op.kind {
            OpKind::Symlink { target, .. } => {
                if there.is_symlink() && fs::read_link(&op.to)? == *target {
                    Content::Same
                } else {
                    Content::Other
                }
            }
            _ => {
                let (from, to) = (op.from.clone(), op.to.clone());
                // What was not known to be saved is read back from storage
                let (verify, controller) = (self.verify || was_writing, self.controller.clone());
                compio::runtime::spawn_blocking(move || {
                    tree_checkpoint::compare(&from, &to, verify, &controller)
                })
                .await
                .map_err(|_| io::Error::other("comparing the copy stopped"))??
            }
        };
        // Written by an earlier run and not touched since
        let untouched = entry
            .as_ref()
            .and_then(|entry| entry.done)
            .is_some_and(|done| done.same_file(&FileIdentity::from(&there)));
        Ok(match content {
            Content::Same => {
                // A match alone does not make it the job's copy, to be replaced unasked later
                if !was_writing {
                    self.planned = None;
                }
                self.op_sel.verified += verified;
                Rechecked::Done
            }
            _ if untouched => Rechecked::Write(true),
            // Cut off while it was written, so nothing is lost with it
            Content::Start if was_writing => {
                fs::remove_file(&op.to)?;
                Rechecked::Write(false)
            }
            Content::Start | Content::Other => Rechecked::Ask,
        })
    }

    /// Continue the copy of a large file from its own checkpoint. If that no longer fits the
    /// files, it is discarded and the reason returned.
    async fn continue_file(
        &mut self,
        file: Checkpoint,
        progress: &Progress,
    ) -> Result<Option<io::ErrorKind>, Box<dyn Error>> {
        let (controller, source) = (self.controller.clone(), file.source().to_path_buf());
        let mut progress = progress.clone();
        let report = move |bytes| {
            progress.current_bytes = bytes;
            let snapshot = progress.snapshot(&source);
            if let Some(total) = snapshot.total_bytes {
                controller.set_progress(snapshot.bytes_done as f32 / total.max(1) as f32);
            }
            controller.set_snapshot(snapshot);
        };
        match copy_checkpoint::continue_copy(file.clone(), &self.controller, report).await {
            Ok(()) => Ok(None),
            // The source or the partial file is gone or changed, or the name was taken
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::InvalidData
                        | io::ErrorKind::NotFound
                        | io::ErrorKind::AlreadyExists
                )
                    // Not when they only cannot be reached
                    && file.reachable() =>
            {
                if let Some(left) = file.discard_interrupted()? {
                    log::warn!("a partial copy may be left at {}", left.display());
                }
                Ok(Some(err.kind()))
            }
            Err(err) => {
                if self.interrupts(&err) {
                    let path = file.destination().display().to_string();
                    self.cut_off = Some(fl!("copy-file-continues", path = path));
                }
                Err(err.into())
            }
        }
    }

    /// The checkpoint for copying `from` to the new file `to`. `None` copies straight to `to`:
    /// for a small file, and wherever a checkpoint cannot be kept.
    async fn save_copy(&mut self, from: &Path, to: &Path) -> Option<SavedCopy> {
        let store = self.recovery.clone()?;
        #[cfg(feature = "gvfs")]
        if is_gvfs_fuse_path(from) || is_gvfs_fuse_path(to) {
            return None;
        }
        let source = fs::symlink_metadata(from).ok()?;
        if !source.is_file() || source.len() < CONFIRM_EVERY {
            return None;
        }
        // Before the name is held, so that nothing found under it is taken for the job's
        if let (Some(tree), Some(planned)) = (&mut self.tree, &self.planned) {
            tree.holding(from, planned, to);
        }
        let (from, to, verify) = (from.to_path_buf(), to.to_path_buf(), self.verify);
        let created =
            compio::runtime::spawn_blocking(move || Checkpoint::create(&store, &from, &to, verify))
                .await
                .ok()?;
        match created {
            Ok((checkpoint, file)) => Some(SavedCopy {
                checkpoint,
                file: Arc::new(file),
                source,
                synced: 0,
            }),
            // Copying straight to the name tells what is wrong with it, if anything is
            Err(err) => {
                log::warn!("copying without a checkpoint: {err}");
                None
            }
        }
    }

    pub fn on_progress<F: OnProgress>(mut self, f: F) -> Self {
        self.on_progress = Box::new(f);
        self
    }

    pub fn on_replace(self, f: impl OnReplace + 'static) -> Self {
        self.on_replace_with_metadata(move |op, count, _| f(op, count))
    }

    pub(super) fn on_replace_with_metadata(
        mut self,
        f: impl for<'a> Fn(
            &'a Op,
            usize,
            Option<fs::Metadata>,
        ) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>>
        + 'static,
    ) -> Self {
        self.on_replace = Box::new(f);
        self
    }

    async fn check_move(&self) -> Result<(), OperationError> {
        if self.moving {
            self.controller
                .check()
                .await
                .map_err(|state| OperationError::from_state(state, &self.controller))?;
        }
        Ok(())
    }

    async fn destination_is_fat(&mut self, parent: &Path) -> Result<bool, OperationError> {
        self.check_move().await?;
        #[cfg(test)]
        if let Some(probe) = self.fat_directory.take() {
            return Ok(probe(parent));
        }
        let parent = parent.to_path_buf();
        let fat = compio::runtime::spawn_blocking(move || is_fat_directory(&parent))
            .await
            .map_err(super::wrap_compio_spawn_error)?;
        self.check_move().await?;
        Ok(fat)
    }

    /// Resolve a conflict with an existing destination file. On `Continue`, the path to write
    /// and whether it is an existing file that must only be replaced once the new one is
    /// complete (the existing file is never removed here).
    async fn replace(
        &mut self,
        op: &Op,
        metadata: Option<fs::Metadata>,
    ) -> Result<ControlFlow<OpResult, (PathBuf, bool)>, Box<dyn Error>> {
        let replace_result = match self.replace_result_opt {
            Some(result) => result,
            None if self.keeping_both => ReplaceResult::KeepBoth(false),
            None => {
                // A name that a Keep both answer, an edit since an interrupted run or another
                // program took after the first count is asked about like the counted ones.
                if !op.skipped.counted.replace(true) {
                    self.remaining_conflicts += 1;
                }
                let answer = (self.on_replace)(op, self.remaining_conflicts, metadata).await;
                self.remaining_conflicts -= 1;
                op.skipped.counted.set(false);
                answer
            }
        };
        self.check_move().await?;

        match replace_result {
            ReplaceResult::Replace(apply_to_all) => {
                let (replacement, preserve_source) = if self.moving {
                    let (from, to) = (op.from.clone(), op.to.clone());
                    let cleanup = self.cleanup_entries.clone();
                    let regular_move = matches!(op.kind, OpKind::Move { .. });
                    let expected_link = op.planned_link();
                    let symlink_target = match &op.kind {
                        OpKind::Symlink {
                            target,
                            move_conflicts: true,
                        } => Some(target.clone()),
                        _ => None,
                    };
                    let copy_across_mounts = self.copy_across_mounts;
                    let kept_by_plan = op.skipped.keep_source.get();
                    compio::runtime::spawn_blocking(move || {
                        let same_file = is_same_file(&from, &to).unwrap_or(false);
                        let preserve_source = kept_by_plan
                            || (copy_across_mounts
                                && same_mount(&from, write_directory(&to, false)) != Some(true));
                        let replacement = if regular_move && (same_file || expected_link.is_some())
                        {
                            match existing_move_link(
                                &from,
                                &to,
                                &cleanup,
                                expected_link,
                                preserve_source,
                            )? {
                                Some(stamp) => Replacement::Reuse(
                                    Commit::Linked(stamp),
                                    ReusedDestination::HardLink,
                                ),
                                None => Replacement::Refuse,
                            }
                        } else if let Some(target) = symlink_target {
                            move_symlink_replacement(
                                &from,
                                &to,
                                &target,
                                same_file,
                                &cleanup,
                                preserve_source,
                            )?
                        } else if same_file {
                            Replacement::Refuse
                        } else {
                            Replacement::Publish
                        };
                        Ok::<_, io::Error>((replacement, preserve_source))
                    })
                    .await
                    .map_err(super::wrap_compio_spawn_error)??
                } else if is_same_file(&op.from, &op.to).unwrap_or(false) {
                    (Replacement::Refuse, false)
                } else {
                    (Replacement::Publish, false)
                };
                self.check_move().await?;
                if matches!(replacement, Replacement::Refuse) {
                    return Err(format!(
                        "{} and {} are the same file",
                        op.from.display(),
                        op.to.display()
                    )
                    .into());
                }
                if apply_to_all {
                    self.replace_result_opt = Some(replace_result);
                }
                if let Replacement::Reuse(commit, destination) = replacement {
                    if preserve_source {
                        op.skipped.keep_source.set(true);
                    }
                    if !op.skipped.keep_source.get() {
                        self.has_reused_destination = true;
                        op.skipped.commit.set(commit);
                        _ = op.skipped.reused.set(destination);
                    } else if matches!(destination, ReusedDestination::HardLink) {
                        // A cross-mount copy must have independent file contents.
                        return Ok(ControlFlow::Continue((op.to.clone(), true)));
                    }
                    return Ok(ControlFlow::Break(OpResult::continue_with(None)));
                }
                Ok(ControlFlow::Continue((op.to.clone(), true)))
            }
            ReplaceResult::KeepBoth(apply_to_all) => match op.to.parent() {
                Some(to_parent) => {
                    if apply_to_all {
                        self.replace_result_opt = Some(replace_result);
                    }
                    self.keeping_both = true;
                    Ok(ControlFlow::Continue((
                        if let Some(destinations) = &mut self.move_destinations {
                            destinations
                                .keep_both(&op.from, to_parent, &self.controller)
                                .await?
                        } else {
                            unique_path(&op.from, to_parent, |path| {
                                self.reserved.contains(path) || fs::symlink_metadata(path).is_ok()
                            })
                        },
                        false,
                    )))
                }
                None => Err(format!("failed to get parent of {}", op.to.display()).into()),
            },
            ReplaceResult::Skip(apply_to_all) => {
                if apply_to_all {
                    self.replace_result_opt = Some(replace_result);
                }
                op.skipped.normal.set(true);
                Ok(ControlFlow::Break(OpResult::skip()))
            }
            ReplaceResult::Cancel => Ok(ControlFlow::Break(OpResult::cancelled())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub current_ops: usize,
    pub total_ops: usize,
    /// Bytes of the current file copied so far.
    pub current_bytes: u64,
    /// Size of the current file, once the copy has opened it.
    pub total_bytes: Option<u64>,
    /// Bytes of the whole operation done before the current op.
    pub bytes_before: u64,
    /// Size of the current file as listed, which `current_bytes` is held to.
    pub item_bytes: u64,
    /// Bytes of the whole operation, when every size was known.
    pub all_bytes: Option<u64>,
    pub files_done: u64,
    pub total_files: u64,
}

impl Progress {
    /// Counts of the whole operation with `path` as the item being processed.
    ///
    /// Bytes only ever grow: a source file that grows while being copied cannot push the
    /// count past the size it was listed with, and the count never passes the total.
    pub fn snapshot(&self, path: &Path) -> ProgressSnapshot {
        let bytes_done = self
            .bytes_before
            .saturating_add(self.current_bytes.min(self.item_bytes));
        ProgressSnapshot {
            // Without a total, a count of bytes would stand alone
            bytes_done: self.all_bytes.map_or(0, |all| bytes_done.min(all)),
            total_bytes: self.all_bytes,
            files_done: self.files_done,
            total_files: Some(self.total_files),
            current_path: Some(path.to_path_buf()),
        }
    }
}

/// Running counts of the whole operation.
#[derive(Default)]
struct Totals {
    bytes_done: u64,
    files_done: u64,
    bytes: Option<u64>,
    files: u64,
}

#[derive(Debug)]
pub enum OpKind {
    Copy,
    Move {
        cross_device_copy: bool,
    },
    PublishStaged,
    Mkdir,
    Remove,
    Rmdir,
    Symlink {
        target: PathBuf,
        move_conflicts: bool,
    },
}

#[derive(Debug)]
pub struct Skip {
    /// Normal operation should be skipped
    pub normal: Cell<bool>,
    /// Cleanup operation should be skipped
    pub cleanup: Cell<bool>,
    /// The whole source item is kept, so no cleanup of it may run. Shared by the item's
    /// operations; set when a move turns out to be a copy across devices.
    pub keep_source: Rc<Cell<bool>>,
    /// How far the destination has come, which the removal of the source depends on.
    commit: Cell<Commit>,
    /// Identity observed when the source was listed.
    source_id: Option<EntryId>,
    reused: OnceCell<ReusedDestination>,
    /// Where the verified copy is, which can differ from the name first planned for it.
    verified_at: OnceCell<PathBuf>,
    /// Keep Both can change the destination of the write after cleanup was planned.
    relocated_to: OnceCell<PathBuf>,
    /// Whether the conflicts still to answer include this file's.
    counted: Cell<bool>,
}

#[derive(Debug)]
pub struct Op {
    pub kind: OpKind,
    pub from: PathBuf,
    pub to: PathBuf,
    pub skipped: Rc<Skip>,
    pub is_cleanup: bool,
    /// Size of the source file at the time it was listed. Zero for anything but a file.
    pub bytes: u64,
    /// A same-inode destination observed before the Replace dialog.
    planned_link: Option<(PathBuf, EntryId)>,
}

impl Op {
    fn planned_link(&self) -> Option<EntryId> {
        self.planned_link
            .as_ref()
            .filter(|(destination, _)| *destination == self.to)
            .map(|(_, id)| *id)
    }

    /// Whether finishing this op finishes one of the files counted in the totals.
    fn counts_as_file(&self) -> bool {
        !self.is_cleanup
            && matches!(
                self.kind,
                OpKind::Copy | OpKind::Move { .. } | OpKind::Symlink { .. }
            )
    }

    fn move_cleanup_op(&self) -> Option<Self> {
        let kind = match self.kind {
            OpKind::Copy | OpKind::Move { .. } | OpKind::Symlink { .. } => OpKind::Remove,
            OpKind::Mkdir => OpKind::Rmdir,
            OpKind::PublishStaged | OpKind::Remove | OpKind::Rmdir => return None,
        };
        Some(Self {
            kind,
            from: self.from.clone(),
            //TODO: it is strange to have `to` here
            to: self.to.clone(),
            skipped: self.skipped.clone(),
            is_cleanup: true,
            bytes: 0,
            planned_link: None,
        })
    }

    async fn run(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
        protected: Option<&Path>,
    ) -> Result<OpResult, Box<dyn Error>> {
        if self.skipped.normal.get()
            || (self.is_cleanup && (self.skipped.cleanup.get() || self.skipped.keep_source.get()))
        {
            return Ok(OpResult::skip());
        }
        if self.is_cleanup && matches!(self.skipped.commit.get(), Commit::Renamed) {
            return Ok(OpResult::continue_with(None));
        }
        if self.is_cleanup
            && ctx.has_reused_destination
            && !ctx.cleanup_entries.entry_matches(&self.from)?
        {
            return Err("kept the source: its directory entry changed during the move".into());
        }

        ctx.name_taken = false;
        ctx.keeping_both = false;
        ctx.note = None;
        let first_to = self.to.clone();
        if let Some(protected) = protected {
            // Let Skip or Cancel resolve the conflict, and let Keep Both choose a free path.
            // A write into a still-needed source must wait for that source to be removed.
            if self.counts_as_file()
                && let ControlFlow::Break(result) = self.resolve_conflict(ctx).await?
            {
                return Ok(result);
            }
            if self.to.starts_with(protected) {
                return Err(format!(
                    "{} is still needed as a source for this move",
                    self.to.display()
                )
                .into());
            }
        }

        ctx.planned = Some(self.to.clone());
        let mut result = self.run_inner(ctx, progress.clone()).await;
        // Ask about what took the name since as if it had been there before
        while matches!(&result, Err(err) if err.is::<NameTaken>()) {
            if let (Some(tree), Some(planned)) = (&mut ctx.tree, &ctx.planned) {
                tree.taken(&self.from, planned, &self.to);
            }
            ctx.name_taken = true;
            result = self.run_inner(ctx, progress.clone()).await;
        }
        if result.is_err() {
            self.skipped.cleanup.set(true);
        }
        if ctx.moving && self.to != first_to {
            _ = self.skipped.relocated_to.set(self.to.clone());
        }
        if self.counts_as_file()
            && matches!(&result, Ok(done) if done.flow == OpFlow::Continue)
            && let (Some(tree), Some(planned)) = (&mut ctx.tree, &ctx.planned)
        {
            tree.copied(&self.from, planned, &self.to);
        }

        result
    }

    async fn run_inner(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
    ) -> Result<OpResult, Box<dyn Error>> {
        match self.kind {
            OpKind::Copy => {
                let overwrite = match ctx.recheck(self, &progress).await? {
                    Rechecked::Done => return Ok(OpResult::continue_with(None)),
                    Rechecked::Write(overwrite) => Some(overwrite),
                    Rechecked::Ask => None,
                };
                return self.run_inner_copy(ctx, progress, overwrite).await;
            }
            OpKind::Move { cross_device_copy } => {
                let overwrite = match self.resolve_conflict(ctx).await? {
                    ControlFlow::Continue(overwrite) => overwrite,
                    ControlFlow::Break(flow) => return Ok(flow),
                };
                if self.skipped.keep_source.get() {
                    return self.run_inner_copy(ctx, progress, Some(overwrite)).await;
                }
                #[cfg(all(test, feature = "gvfs"))]
                if ctx.force_gio_copy {
                    return self.run_inner_copy(ctx, progress, Some(overwrite)).await;
                }
                // When overwriting, link to a temporary name and rename it over `to` so the
                // existing file is kept until the new one is in place.
                let link = if overwrite {
                    temp_path_beside(&self.to)
                } else {
                    self.to.clone()
                };
                let source = SourceStamp::of(&self.from)?;
                #[cfg(test)]
                if let Some(hook) = ctx.between_source_stamp_and_link.take() {
                    hook();
                }
                ctx.check_move().await?;
                // This is atomic and ensures `to` is not created by any other process
                let linked = async {
                    #[cfg(test)]
                    if let Some(before_link) = ctx.before_hard_link.take() {
                        before_link(&link)?;
                    }
                    compio::fs::hard_link(&self.from, &link).await
                }
                .await;
                match destination::acknowledge(Stage::Publish, &link, linked) {
                    Ok(()) => {
                        if overwrite {
                            self.rename_into_place(ctx, &link).await?;
                        }
                        #[cfg(test)]
                        if let Some(after_link) = &ctx.after_link {
                            after_link();
                        }
                        self.skipped.commit.set(Commit::Linked(source));
                    }
                    Err(err) => {
                        // https://docs.rs/windows-sys/latest/windows_sys/Win32/Foundation/constant.ERROR_NOT_SAME_DEVICE.html
                        const EXDEV: i32 = libc::EXDEV as _;

                        let across_devices = err.raw_os_error() == Some(EXDEV);
                        let without_links =
                            matches!(err.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP));
                        let fat_without_links = if without_links && let Some(parent) = link.parent()
                        {
                            ctx.destination_is_fat(parent).await?
                        } else {
                            false
                        };
                        if across_devices || fat_without_links {
                            if across_devices && cross_device_copy {
                                // Do not clean up if cross_device_copy is set. Cleanup runs
                                // after all copies, so folders holding the copy are kept too.
                                self.skipped.keep_source.set(true);
                            }

                            // VFAT also needs to copy a same-device replacement because it has no hard links.
                            return self.run_inner_copy(ctx, progress, Some(overwrite)).await;
                        }
                        if without_links {
                            return self.rename_source(ctx, progress, overwrite).await;
                        }
                        if overwrite && destination::unanswered(&err) {
                            // We cannot tell whether we created the staging name.
                            return Err(Box::new(Unconfirmed(format!(
                                "{}: {err}",
                                link.display()
                            ))));
                        }
                        return Err(self.create_error(ctx, err, overwrite));
                    }
                }
            }
            OpKind::PublishStaged => {
                ctx.check_move().await?;
                let from = self
                    .skipped
                    .relocated_to
                    .get()
                    .unwrap_or(&self.from)
                    .clone();
                let to = self.to.clone();
                let controller = ctx.controller.clone();
                let renamed = compio::runtime::spawn_blocking(move || {
                    if controller.is_cancelled() || controller.is_failed() {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "move stopped"));
                    }
                    destination::publish_noclobber(&from, &to)
                })
                .await
                .map_err(super::wrap_compio_spawn_error)?;
                destination::acknowledge(Stage::Publish, &self.to, renamed)
                    .map_err(|err| ctx.commit_error(err))?;
            }
            OpKind::Mkdir => {
                ctx.check_move().await?;
                compio::fs::create_dir_all(&self.to)
                    .await
                    .map_err(|err| ctx.commit_error(err))?;
            }
            OpKind::Remove => {
                if let Some(reused) = self.skipped.reused.get()
                    && ((ctx.copy_across_mounts
                        && same_mount(&self.from, write_directory(&self.to, false)) != Some(true))
                        || !reused.still_valid(
                            &self.from,
                            &self.to,
                            &ctx.cleanup_entries,
                            self.skipped.commit.get(),
                        )?)
                {
                    return Err(
                        "kept the source: the reused destination no longer matches the move".into(),
                    );
                }
                let source = SourceStamp::of(&self.from)?;
                let stopped = ctx.controller.is_cancelled() || ctx.controller.is_failed();
                let copy = self
                    .skipped
                    .verified_at
                    .get()
                    .and_then(|path| SourceStamp::of(path).ok());
                if !may_remove_source(stopped, self.skipped.commit.get(), source, copy) {
                    return Err("kept the source: it or its verified copy changed during \
                                the move, or the move was stopped"
                        .into());
                }
                compio::fs::remove_file(&self.from).await?;
            }
            OpKind::Rmdir => {
                compio::fs::remove_dir(&self.from).await?;
            }
            OpKind::Symlink { ref target, .. } => {
                let target = target.clone();
                let overwrite = match ctx.recheck(self, &progress).await? {
                    Rechecked::Done => return Ok(OpResult::continue_with(None)),
                    Rechecked::Write(overwrite) => overwrite,
                    Rechecked::Ask => match self.resolve_conflict(ctx).await? {
                        ControlFlow::Continue(overwrite) => overwrite,
                        ControlFlow::Break(flow) => return Ok(flow),
                    },
                };
                let link = if overwrite {
                    temp_path_beside(&self.to)
                } else {
                    self.to.clone()
                };
                let source = SourceStamp::of(&self.from)?;
                #[cfg(test)]
                if let Some(hook) = ctx.between_source_stamp_and_link.take() {
                    hook();
                }
                // `target` was read when the source was listed
                let listed = fs::read_link(&self.from)? == target;
                ctx.check_move().await?;
                let linked = std::os::unix::fs::symlink(&target, &link);
                destination::acknowledge(Stage::Publish, &link, linked)
                    .map_err(|err| self.create_error(ctx, err, overwrite))?;
                if overwrite {
                    self.rename_into_place(ctx, &link).await?;
                }
                #[cfg(test)]
                if let Some(after_link) = &ctx.after_link {
                    after_link();
                }
                if listed {
                    self.skipped.commit.set(Commit::Copied(source));
                }
            }
        }
        Ok(OpResult::continue_with(None))
    }

    /// Ask what to do if `to` is an existing file. `Continue(true)` means that `to` is an
    /// existing file which must be replaced only once the new contents are complete.
    async fn resolve_conflict(
        &mut self,
        ctx: &mut Context,
    ) -> Result<ControlFlow<OpResult, bool>, Box<dyn Error>> {
        let entry = self.conflict().await?;
        ctx.check_move().await?;
        let Some(entry) = entry else {
            // A folder, or something that is gone again
            if ctx.name_taken {
                return Err(NameTaken(self.to.clone()).to_string().into());
            }
            if self.planned_link().is_some() {
                return Err(
                    "kept the source: the hard-link destination changed before Replace".into(),
                );
            }
            return Ok(ControlFlow::Continue(false));
        };
        // The question of a copy shows the file that a link leads to, if there is one
        let metadata = (ctx.moving || !self.to.is_file()).then_some(entry);
        match ctx.replace(self, metadata).await? {
            ControlFlow::Continue((to, overwrite)) => {
                self.to = to;
                Ok(ControlFlow::Continue(overwrite))
            }
            ControlFlow::Break(flow) => Ok(ControlFlow::Break(flow)),
        }
    }

    /// The file or link at the destination. A link is replaced itself, also one that leads
    /// nowhere. The conflict dialog can use the same metadata.
    async fn conflict(&self) -> Result<Option<fs::Metadata>, OperationError> {
        let to = self.to.clone();
        compio::runtime::spawn_blocking(move || {
            move_destinations::probe(&to)
                .ok()
                .filter(|entry| entry.is_file() || entry.is_symlink())
        })
        .await
        .map_err(super::wrap_compio_spawn_error)
    }

    /// The error of creating the destination, which tells if something has taken its name.
    fn create_error(&self, ctx: &Context, err: io::Error, overwrite: bool) -> Box<dyn Error> {
        if !overwrite && err.kind() == io::ErrorKind::AlreadyExists {
            Box::new(NameTaken(self.to.clone()))
        } else {
            ctx.commit_error(err)
        }
    }

    /// Move the source itself, for filesystems without hard links.
    async fn rename_source(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
        overwrite: bool,
    ) -> Result<OpResult, Box<dyn Error>> {
        ctx.check_move().await?;
        let (from, to) = (self.from.clone(), self.to.clone());
        let renamed = compio::runtime::spawn_blocking(move || {
            if overwrite {
                fs::rename(from, to)
            } else {
                destination::rename_new(&from, &to)
            }
        })
        .await
        .map_err(super::wrap_compio_spawn_error)?;
        match destination::acknowledge(Stage::Publish, &self.to, renamed) {
            Ok(()) => {
                self.skipped.commit.set(Commit::Renamed);
                // The source is gone, so this file is moved whatever fails later
                if let Some(destinations) = &mut ctx.move_destinations {
                    destinations.record_completed(&self.from, &self.to);
                }
                let folder = self.to.parent().unwrap_or(Path::new("."));
                let saved = async {
                    destination::reach(Stage::Save, folder)?;
                    compio::fs::File::open(folder).await?.sync_all().await
                }
                .await;
                destination::acknowledge(Stage::Save, folder, saved)
                    .map_err(|err| Unconfirmed(format!("{}: {err}", folder.display())))?;
                Ok(OpResult::continue_with(None))
            }
            // Only creating a new file is left to not replace anything
            Err(err) if !overwrite && err.kind() == io::ErrorKind::Unsupported => {
                self.run_inner_copy(ctx, progress, Some(overwrite)).await
            }
            Err(err) => Err(self.create_error(ctx, err, overwrite)),
        }
    }

    /// Atomically move the completed `temp` file over `self.to`. A failure removes `temp`, unless
    /// the outcome is unconfirmed: then it stays and the error names it.
    async fn rename_into_place(
        &self,
        ctx: &mut Context,
        temp: &Path,
    ) -> Result<(), Box<dyn Error>> {
        if let Err(stopped) = ctx.check_move().await {
            _ = compio::fs::remove_file(temp).await;
            return Err(stopped.into());
        }
        let renamed = compio::fs::rename(temp, &self.to).await;
        if let Err(err) = destination::acknowledge(Stage::Publish, &self.to, renamed) {
            let err = ctx.commit_error(err);
            if err.is::<Unconfirmed>() {
                // It may be in place or not, and if not, it is all there is of the new file
                ctx.note = Some(left_note(temp));
            } else {
                _ = compio::fs::remove_file(temp).await;
            }
            return Err(err);
        }
        Ok(())
    }

    /// Copy the file. `overwrite` is `None` when the conflict with an existing destination has
    /// not been resolved yet. An existing destination is replaced by renaming a temporary file
    /// over it, so it stays intact if the copy fails or is cancelled.
    async fn run_inner_copy(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
        overwrite: Option<bool>,
    ) -> Result<OpResult, Box<dyn Error>> {
        let overwrite = match overwrite {
            Some(overwrite) => overwrite,
            None => match self.resolve_conflict(ctx).await? {
                ControlFlow::Continue(overwrite) => overwrite,
                ControlFlow::Break(flow) => return Ok(flow),
            },
        };

        ctx.check_move().await?;
        // Taken before reading, so that any change made while copying shows
        let source = SourceStamp::of(&self.from)?;

        let final_to = self.to.clone();
        // A move removes sources and a replacement takes a name that is in use, which
        // continuing a copy does not do
        let mut saved = if overwrite || ctx.moving {
            None
        } else {
            ctx.save_copy(&self.from, &self.to).await
        };
        // Before the new name exists, so that what is cut off under it is known to be ours
        if !overwrite
            && saved.is_none()
            && let (Some(tree), Some(planned)) = (&mut ctx.tree, &ctx.planned)
        {
            tree.writing(&self.from, planned, &self.to);
        }
        if let Some(saved) = &saved {
            self.to = saved.checkpoint.partial().to_path_buf();
        } else if overwrite {
            self.to = temp_path_beside(&final_to);
        }

        crate::operation::actively_writing_add(self.to.clone());
        if saved.is_some() {
            // The empty file holding the name, which gets its content only at the end
            crate::operation::actively_writing_add(final_to.clone());
        }
        ctx.written = Written::Nothing;
        let mut result = self.copy(ctx, progress, &mut saved, overwrite).await;
        let mut verified = None;
        if ctx.verify
            && let Ok(copied) = &mut result
        {
            // Compared while still under a temporary name, so a bad copy replaces nothing
            let written = copied.sync_file.take();
            match self.verify_copy(ctx, written, &final_to).await {
                Ok(stamp) => verified = Some(stamp),
                Err(err) => result = Err(err),
            }
        }
        #[cfg(feature = "gvfs")]
        if ctx.moving {
            result = result.map_err(unconfirmed_gio);
        }
        let checkpointed = saved.is_some();
        // Whether storage was disconnected under this file
        let mut cut_off = result
            .as_ref()
            .err()
            .is_some_and(|err| ctx.interrupts(err.as_ref()));
        if let Some(mut saved) = saved {
            if result.is_ok()
                && let Err(err) = saved.publish().await
            {
                cut_off = ctx.interrupts(&err);
                result = Err(if err.kind() == io::ErrorKind::AlreadyExists {
                    // The name was held, so what has it now is another's, and stays so
                    if let (Some(tree), Some(planned)) = (&mut ctx.tree, &ctx.planned) {
                        tree.taken(&self.from, planned, &final_to);
                    }
                    let path = final_to.display().to_string();
                    fl!("copy-name-lost", path = path).into()
                } else {
                    ctx.commit_error(err)
                });
            }
            if result.is_err()
                && !cut_off
                && let Err(left) = saved.discard()
            {
                ctx.note = Some(left_note(&left));
            }
            crate::operation::actively_writing_remove(&self.to);
            crate::operation::actively_writing_remove(&final_to);
            self.to = final_to.clone();
        } else {
            // What may be a complete file stays for the user to check
            let uncertain = matches!(&result, Err(err) if err.is::<Unconfirmed>());
            #[cfg(test)]
            let uncertain = uncertain || destination::connected(&self.to).is_err();
            let stopped_gio = matches!(&result, Err(err) if matches!(err.downcast_ref(), Some(GioCopyError::Controller(_))));
            if result.is_err() && !stopped_gio {
                let left = if uncertain {
                    // The final name is in the message already
                    if overwrite {
                        Err(self.to.clone())
                    } else {
                        Ok(())
                    }
                } else {
                    self.remove_written(ctx).await
                };
                // A retry writes again what is known to be its own
                if let Err(left) = left
                    && (!cut_off || uncertain || matches!(ctx.written, Written::Unknown))
                {
                    ctx.note = Some(left_note(&left));
                }
            }
            crate::operation::actively_writing_remove(&self.to);
        }

        if cut_off {
            ctx.kept_file |= checkpointed;
            ctx.cut_off = Some(self.retry_note(&final_to, checkpointed, overwrite));
        }
        // The checkpoint of a published file saved it; its record is only claimed if kept
        if !overwrite
            && (if checkpointed {
                cut_off
            } else {
                result.is_ok() || matches!(ctx.written, Written::Created(_))
            })
            && let Some(planned) = &ctx.planned
        {
            ctx.unsaved.push((
                self.from.clone(),
                planned.clone(),
                final_to.clone(),
                checkpointed,
            ));
        }

        if overwrite {
            let temp = std::mem::replace(&mut self.to, final_to);
            if result.is_ok()
                && let Err(err) = self.rename_into_place(ctx, &temp).await
            {
                result = Err(err);
            }
        }
        if !overwrite && matches!(&result, Err(err) if already_exists(err.as_ref())) {
            return Err(Box::new(NameTaken(self.to.clone())));
        }
        if result.is_ok() {
            let commit = match verified {
                Some(mut destination) => {
                    // The rename into place may have given the copy a new identity
                    if overwrite {
                        ctx.check_move().await?;
                        destination =
                            SourceStamp::of(&self.to).map_err(|err| ctx.commit_error(err))?;
                    }
                    _ = self.skipped.verified_at.set(self.to.clone());
                    ctx.op_sel.verified += 1;
                    Commit::Verified {
                        source,
                        destination,
                    }
                }
                None => Commit::Copied(source),
            };
            self.skipped.commit.set(commit);
        }
        result
    }

    /// Remove what a failed write left at `self.to`. Fails with where something may remain,
    /// because it could not be removed or may be another program's file.
    async fn remove_written(&self, ctx: &Context) -> Result<(), PathBuf> {
        let (path, written) = (self.to.clone(), ctx.written);
        compio::runtime::spawn_blocking(move || match written {
            Written::Nothing => Ok(()),
            // Only this job uses that name, so there is no other file to tell it from
            Written::Temporary(id) => match fs::symlink_metadata(&path) {
                Ok(there) if id.is_some_and(|id| entry_id(&there) != Some(id)) => Err(path),
                Ok(_) => fs::remove_file(&path).map_err(|_| path),
                Err(_) => Err(path),
            },
            Written::Created(id) => {
                destination::remove_own(&path, |there| entry_id(there) == Some(id))
            }
            Written::Unknown => Err(path),
        })
        .await
        .unwrap_or_else(|_| Err(self.to.clone()))
    }

    /// What retrying a disconnected copy does with this file, and why.
    fn retry_note(&self, to: &Path, checkpointed: bool, overwrite: bool) -> String {
        let path = to.display().to_string();
        if checkpointed {
            return fl!("copy-file-continues", path = path);
        }
        #[cfg(feature = "gvfs")]
        if is_gvfs_fuse_path(&self.from) || is_gvfs_fuse_path(to) {
            return fl!("copy-restarts-connection", path = path);
        }
        if overwrite {
            fl!("copy-restarts-replacement", path = path)
        } else if self.bytes < CONFIRM_EVERY {
            let size = crate::format_size(CONFIRM_EVERY);
            fl!("copy-restarts-small", path = path, size = size)
        } else {
            fl!("copy-restarts-unsaved", path = path)
        }
    }

    /// Save the copy at `self.to` and read it back against the source. Anything but the same
    /// content is an error. Returns the stamp of the copy that was compared.
    ///
    /// `written` is the file to sync before reading it back. For a GIO fallback during a move,
    /// this is the reopened destination.
    async fn verify_copy(
        &self,
        ctx: &Context,
        written: Option<compio::fs::File>,
        final_to: &Path,
    ) -> Result<SourceStamp, Box<dyn Error>> {
        if let Some(file) = written {
            let synced = file.sync_all().await;
            #[cfg(test)]
            let synced = if ctx.fail_sync && synced.is_ok() {
                Err(io::Error::from_raw_os_error(libc::ENOSPC))
            } else {
                synced
            };
            destination::acknowledge(Stage::Save, &self.to, synced)
                .map_err(|err| ctx.save_error(final_to, err))?;
            file.close()
                .await
                .map_err(|err| ctx.save_error(final_to, err))?;
        }

        let stamp = SourceStamp::of(&self.to).map_err(|err| ctx.commit_error(err))?;
        let same = verify::same_content(&self.from, &self.to, &ctx.controller)
            .await
            .map_err(|interrupted| match interrupted {
                Interrupted::Source(err) => err.into(),
                Interrupted::Copy(err) => ctx.commit_error(err),
                Interrupted::Stopped(state) => {
                    OperationError::from_state(state, &ctx.controller).into()
                }
            })?;
        // A copy written to while it was read was not compared as it is now
        if !same || SourceStamp::of(&self.to).ok() != Some(stamp) {
            let path = final_to.display().to_string();
            return Err(fl!("verification-failed", path = path).into());
        }
        Ok(stamp)
    }

    /// Write the content of the source to `self.to`: a new file, or the partial file of
    /// `saved`. `temporary` tells that the name was made up for this write.
    async fn copy(
        &mut self,
        ctx: &mut Context,
        mut progress: Progress,
        saved: &mut Option<SavedCopy>,
        temporary: bool,
    ) -> Result<OpResult, Box<dyn Error>> {
        #[cfg(test)]
        if let Some(before_open) = ctx.before_copy_open.take() {
            before_open(&self.to);
        }
        let (from_file_open_result, metadata, to_file_open_result) = cosmic::iced::futures::join!(
            async {
                compio::fs::OpenOptions::new()
                    .read(true)
                    .open(&self.from)
                    .await
                    .with_context(|| format!("failed to open {} for reading", self.from.display(),))
            },
            async { compio::fs::metadata(&self.from).await.ok() },
            async {
                let mut options = compio::fs::OpenOptions::new();
                options.write(true);
                if saved.is_some() {
                    options.custom_flags(libc::O_NOFOLLOW);
                } else {
                    // This is atomic and ensures `to` is not created by any other process
                    options.create_new(true);
                }
                options.open(&self.to).await
            }
        );

        #[cfg(all(test, feature = "gvfs"))]
        let to_file_open_result = if std::mem::take(&mut ctx.refuse_create) {
            assert!(
                to_file_open_result.is_err(),
                "the test is to take the name first"
            );
            Err(io::ErrorKind::Unsupported.into())
        } else {
            to_file_open_result
        };
        // The destination may have been created even if the source open failed.
        if saved.is_none()
            && let Ok(file) = &to_file_open_result
        {
            ctx.written = match created_file(file, &self.to).await {
                Written::Created(id) if temporary => Written::Temporary(Some(id)),
                _ if temporary => Written::Temporary(None),
                created => created,
            };
        }
        let from_file = match from_file_open_result {
            Ok(file) => file,
            Err(err) => {
                if let Ok(file) = to_file_open_result {
                    _ = file.close().await;
                }
                return Err(err.into());
            }
        };

        let mut to_file = match to_file_open_result {
            Ok(file) => file,
            // There is something under the name, which is for the user to decide about
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {
                _ = from_file.close().await;
                return Err(why.into());
            }
            // There is nothing to fall back on for a partial file that was just created
            Err(why) if saved.is_some() => {
                _ = from_file.close().await;
                return Err(why)
                    .with_context(|| format!("failed to open {} for writing", self.to.display()))
                    .map_err(Into::into);
            }
            #[cfg(not(feature = "gvfs"))]
            Err(why) => {
                _ = from_file.close().await;
                let path = self.to.display().to_string();
                ctx.note = Some(Note::Advice(fl!("copy-not-created", path = path)));
                return Err(why)
                    .with_context(|| format!("failed to open {} for writing", self.to.display()))
                    .map_err(Into::into);
            }
            #[cfg(feature = "gvfs")]
            Err(why) => {
                tracing::warn!(?why, "failed to create {}, trying gio", self.to.display());
                _ = from_file.close().await;
                return self.gio_file_copy(ctx, progress, temporary).await;
            }
        };
        progress.total_bytes = metadata.as_ref().map(|m| m.len());
        (ctx.on_progress)(self, &progress);

        // A partial file stays private and writable until it gets its name
        if saved.is_none()
            && let Some(metadata) = metadata.as_ref()
            && let Err(why) = to_file.set_permissions(metadata.permissions()).await
        {
            // This error is not propagated upwards as some filesystems do not support setting permissions
            if !matches!(why.kind(), std::io::ErrorKind::Unsupported) {
                tracing::warn!(?why, "failed to set permissions for {}", self.to.display(),);
            }
        }

        let mut last_progress_update = Instant::now();
        // io_uring/IOCP requires transferring ownership of the buffer to the kernel.
        let mut buf_in = std::mem::take(&mut ctx.buf);
        let mut pos = 0;

        loop {
            let BufResult(result, buf_out) = from_file.read_at(buf_in, pos).await;

            let count = match result {
                Ok(0) => {
                    buf_in = buf_out;
                    break;
                }
                Ok(count) => count,
                Err(why) => {
                    ctx.buf = buf_out;
                    _ = futures::future::join(from_file.close(), to_file.close()).await;

                    #[cfg(feature = "gvfs")]
                    if is_gvfs_fuse_path(&self.from) && self.remove_written(ctx).await.is_ok() {
                        tracing::warn!(
                            ?why,
                            "read failed on gvfs FUSE path {}, falling back to gio copy",
                            self.from.display()
                        );
                        return self.gio_file_copy(ctx, progress, temporary).await;
                    }

                    tracing::error!("failed to read: {:?}", why);
                    return Err(why).context("failed to read")?;
                }
            };

            let BufResult(result, buf_out_slice) =
                to_file.write_all_at(buf_out.slice(..count), pos).await;
            let buf_out = buf_out_slice.into_inner();
            #[cfg(test)]
            let result = result.and_then(|()| {
                #[cfg(feature = "gvfs")]
                if ctx.force_gio_copy {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                destination::reach(Stage::Write, &self.to)
            });

            if let Err(why) = result {
                #[cfg(feature = "gvfs")]
                if let std::io::ErrorKind::Unsupported = why.kind() {
                    ctx.buf = buf_out;
                    _ = futures::future::join(from_file.close(), to_file.close()).await;
                    // GIO writes the destination itself, which leaves nothing to continue
                    let freed = match saved.take() {
                        Some(saved) => {
                            crate::operation::actively_writing_remove(&self.to);
                            self.to = saved.checkpoint.destination().to_path_buf();
                            saved.discard()
                        }
                        None => self.remove_written(ctx).await,
                    };
                    // It needs the name to be free again
                    match freed {
                        Ok(()) => return self.gio_file_copy(ctx, progress, temporary).await,
                        Err(left) => {
                            ctx.written = Written::Nothing;
                            ctx.note = Some(left_note(&left));
                        }
                    }
                    return Err(why).context("failed to write")?;
                }

                tracing::error!("failed to write: {:?}", why);
                ctx.buf = buf_out;
                _ = futures::future::join(from_file.close(), to_file.close()).await;
                return Err(why).context("failed to write")?;
            }

            progress.current_bytes += count as u64;
            pos += count as u64;

            if let Some(saved) = saved.as_mut()
                && pos - saved.synced >= CONFIRM_EVERY
                && let Err(why) = saved.confirm(pos).await
            {
                ctx.buf = buf_out;
                _ = futures::future::join(from_file.close(), to_file.close()).await;
                return Err(why).context("failed to save")?;
            }

            #[cfg(test)]
            throttle_copy(count as u64).await;

            // A test can also slow or hold only the copies of one folder
            #[cfg(test)]
            crate::operation::reader::throttle::wait_async(&ctx.controller).await;

            #[cfg(test)]
            if ctx.fail_copy_after.is_some_and(|limit| pos >= limit) {
                ctx.buf = buf_out;
                _ = futures::future::join(from_file.close(), to_file.close()).await;
                return Err(std::io::Error::other("injected failure"))
                    .context("failed to write")?;
            }

            let current = Instant::now();
            if current.duration_since(last_progress_update) >= PROGRESS_INTERVAL {
                last_progress_update = current;
                (ctx.on_progress)(self, &progress);

                if let Err(state) = ctx.controller.check().await {
                    ctx.buf = buf_out;
                    tracing::warn!(
                        "operation to copy from {:?} to {:?} cancelled",
                        self.from,
                        self.to
                    );
                    _ = futures::future::join(from_file.close(), to_file.close()).await;
                    return Err(OperationError::from_state(state, &ctx.controller).into());
                }
            }

            buf_in = buf_out;
        }

        ctx.buf = buf_in;

        if let Some(metadata) = metadata.as_ref() {
            let mut times = fs::FileTimes::new();
            if let Ok(time) = metadata.modified() {
                times = times.set_modified(time);
            }
            if let Ok(time) = metadata.accessed() {
                times = times.set_accessed(time);
            }
            //TODO: upstream set_times implementation to compio?
            let op = AsyncifyFd::new(to_file.to_shared_fd(), move |file: &std::fs::File| {
                BufResult(file.set_times(times).map(|_| 0), ())
            });
            match compio::runtime::submit(op).await.0.map(|_| ()) {
                Ok(()) => {
                    tracing::info!("set times for {} to {:?}", self.to.display(), times);
                }
                Err(why) => {
                    if !matches!(why.kind(), std::io::ErrorKind::Unsupported) {
                        tracing::error!(?why, "failed to set times for {}", self.to.display());
                    }
                }
            }
        }

        Ok(OpResult::continue_with(Some(to_file)))
    }

    /// Report what GIO answered without treating an outstanding remote write as stopped.
    #[cfg(feature = "gvfs")]
    fn gio_stopped(&self, result: Option<Result<(), glib::Error>>, remote: bool) -> GioCopyError {
        let path = self.to.display().to_string();
        let source = self.from.display().to_string();
        let kind = match result {
            Some(Err(err)) if err.matches(gio::IOErrorEnum::Cancelled) && !remote => {
                OperationErrorType::LeftBehind(fl!(
                    "gio-copy-cancelled",
                    path = path,
                    source = source
                ))
            }
            Some(Err(err)) if err.matches(gio::IOErrorEnum::Cancelled) => {
                OperationErrorType::Unconfirmed(fl!(
                    "gio-copy-cancel-unconfirmed",
                    path = path,
                    source = source
                ))
            }
            Some(Ok(())) => OperationErrorType::Unconfirmed(fl!(
                "gio-copy-finished-before-cancel",
                path = path,
                source = source
            )),
            Some(Err(err)) => OperationErrorType::Unconfirmed(fl!(
                "gio-copy-stop-error",
                path = path,
                source = source,
                error = err.to_string()
            )),
            None => OperationErrorType::Unconfirmed(fl!(
                "gio-copy-stop-no-response",
                path = path,
                source = source
            )),
        };
        GioCopyError::Controller(OperationError { kind })
    }

    /// Fallback mechanism in the event that unsupported I/O error errors occur.
    /// Fixes unsupported errors when copying large files over MTP.
    /// TODO: Find what Gio.File does to work around this.
    ///
    /// GIO creates the file and fails if something has its name. It is never told to overwrite.
    #[cfg(feature = "gvfs")]
    async fn gio_file_copy(
        &self,
        ctx: &mut Context,
        mut progress: Progress,
        temporary: bool,
    ) -> Result<OpResult, Box<dyn Error>> {
        let flags = gio::FileCopyFlags::ALL_METADATA;
        ctx.written = if temporary {
            Written::Temporary(None)
        } else {
            Written::Unknown
        };

        let from = gio::File::for_path(&self.from);
        let to = gio::File::for_path(&self.to);
        let remote = !from.is_native()
            || !to.is_native()
            || is_gvfs_fuse_path(&self.from)
            || is_gvfs_fuse_path(&self.to);
        let cancellable = gio::Cancellable::new();
        if matches!(
            ctx.controller.state(),
            ControllerState::Cancelled | ControllerState::Failed
        ) {
            cancellable.cancel();
        }
        let worker_cancellable = cancellable.clone();
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, rx) = tokio::sync::oneshot::channel();

        #[cfg(test)]
        let before_gio_start = ctx.before_gio_start.take();
        let _task = compio::runtime::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(before_start) = before_gio_start {
                before_start(&worker_cancellable);
            }
            let glib_context = glib::MainContext::new();
            let glib_loop = glib::MainLoop::new(Some(&glib_context), false);
            glib_context.with_thread_default(move || {
                let completion_loop = glib_loop.clone();
                from.copy_async(
                    &to,
                    flags,
                    glib::Priority::LOW,
                    Some(&worker_cancellable),
                    Some(Box::new(move |current_bytes, _| {
                        _ = progress_tx.send(current_bytes);
                    })),
                    move |result| {
                        _ = tx.send(result);
                        completion_loop.quit();
                    },
                );
                glib_loop.run();
            })
        });

        let mut last_progress_update = Instant::now();
        let mut rx = rx.fuse();
        // GIO cannot pause a copy. Request cancellation independently of its progress,
        // including while a pause is pending. A service that never answers must not keep
        // the job waiting indefinitely.
        let stopped = async {
            ctx.controller.until_stopped().await;
            cancellable.cancel();
            compio::time::sleep(Duration::from_secs(5)).await;
        }
        .fuse();
        let mut stopped = std::pin::pin!(stopped);
        let result = loop {
            futures::select_biased! {
                result = rx => {
                    break result.ok();
                },
                _ = stopped => {
                    break None;
                },
                value = progress_rx.recv().fuse() => {
                    if let Some(current_bytes) = value {
                        progress.current_bytes = current_bytes as u64;
                        let current = Instant::now();
                        if current.duration_since(last_progress_update).as_millis() > 49 {
                            last_progress_update = current;
                            (ctx.on_progress)(self, &progress);
                        }
                    }
                },
            }
        };

        #[cfg(test)]
        let result = match ctx.gio_error {
            Some(kind) => {
                result.map(|result| result.and(Err(glib::Error::new(kind, "injected failure"))))
            }
            None => result,
        };

        if matches!(
            ctx.controller.state(),
            ControllerState::Cancelled | ControllerState::Failed
        ) || matches!(&result, Some(Err(err)) if err.matches(gio::IOErrorEnum::Cancelled))
        {
            // A service can report cancellation before outstanding remote writes finish.
            // Even a completed copy must stay under its current name after a cancellation.
            ctx.written = Written::Unknown;
            if let (Some(tree), Some(planned)) = (&mut ctx.tree, &ctx.planned) {
                tree.taken(&self.from, planned, &self.to);
            }
            let error = self.gio_stopped(result, remote);
            ctx.controller.cancel();
            return Err(error.into());
        }

        let result = result.ok_or_else(|| {
            GioCopyError::GLib(glib::Error::new(
                gio::IOErrorEnum::Failed,
                "GIO copy ended without a response",
            ))
        });
        if let Err(err) = result.and_then(|result| result.map_err(GioCopyError::GLib)) {
            let nothing = matches!(fs::symlink_metadata(&self.to), Err(err)
                if err.kind() == io::ErrorKind::NotFound);
            if already_exists(&err) {
                ctx.written = Written::Nothing;
            } else if nothing {
                ctx.written = Written::Nothing;
                if !matches!(&err, GioCopyError::GLib(cause) if cause.matches(gio::IOErrorEnum::NotSupported))
                {
                    let path = self.to.display().to_string();
                    ctx.note = Some(Note::Advice(fl!("copy-not-created", path = path)));
                }
            }
            return Err(err.into());
        }

        if !ctx.moving {
            return Ok(OpResult::continue_with(None));
        }
        // Reopen the completed copy so the move saves its data before removal.
        let file = compio::fs::File::open(&self.to)
            .await
            .map_err(|err| ctx.save_error(&self.to, err))?;
        Ok(OpResult::continue_with(Some(file)))
    }
}

#[cfg(all(test, unix))]
mod tests;
