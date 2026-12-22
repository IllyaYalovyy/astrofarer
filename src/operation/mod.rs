use astrofarer_core::progress::ProgressSnapshot;
use compio::runtime::JoinError;
use cosmic::iced::futures::channel::mpsc::Sender;
use cosmic::iced::futures::{self, SinkExt, StreamExt, stream};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{Mutex as TokioMutex, mpsc};
use walkdir::WalkDir;
use zip::AesMode::Aes256;

use crate::app::{
    ArchiveType, CompressionLevel, CompressionThreads, DialogPage, Message, REPLACE_BUTTON_ID,
};
use crate::config::IconSizes;
use crate::item::{get_filename_from_path, item_from_entry, item_from_path};
use crate::spawn_detached::spawn_detached;
use crate::trash::{Trash, TrashExt, TrashItem};
use crate::{archive, fl};

pub use self::controller::{Controller, ControllerState, ControllerStatus};
pub use astrofarer_core::controller;

pub use notifiers::*;
mod notifiers;

pub use self::reader::OpReader;
pub(crate) use self::reader::{Controlled, checkpoint};
pub mod reader;

mod checkpoint_lock;
pub(crate) mod copy_checkpoint;
use self::copy_checkpoint::Checkpoint;
pub use self::copy_checkpoint::{InterruptedCopy, InterruptedTree};
pub(crate) mod tree_checkpoint;
use self::tree_checkpoint::TreeRecord;

pub(crate) mod destination;
use self::destination::{FirstError, Recorded, Stage, StagedFile};

pub(crate) mod extraction;

mod move_destinations;
use self::move_destinations::MoveDestinations;

mod template;

pub mod progress_text;
pub mod progress_view;

#[cfg(test)]
mod progress_evidence;
#[cfg(test)]
pub(crate) mod test_support;

use self::recursive::{Context, Method, Op, Progress};
pub mod recursive;
mod source_removal;
pub(crate) mod verify;

async fn handle_replace(
    msg_tx: Arc<TokioMutex<Sender<Message>>>,
    file_from: PathBuf,
    file_to: PathBuf,
    multiple: bool,
    conflict_count: usize,
    move_conflict: Option<fs::Metadata>,
    controller: Controller,
) -> ReplaceResult {
    let items = if let Some(to_metadata) = move_conflict {
        let prepared = compio::runtime::spawn_blocking(move || {
            let sizes = IconSizes::default();
            let from_name = get_filename_from_path(&file_from)?;
            let to_name = get_filename_from_path(&file_to)?;
            let from_metadata = move_destinations::probe(&file_from).map_err(|err| {
                format!("failed to read metadata for {}: {err}", file_from.display())
            })?;
            let from_link_target = from_metadata
                .is_symlink()
                .then(|| fs::read_link(&file_from).ok())
                .flatten();
            let to_link_target = to_metadata
                .is_symlink()
                .then(|| fs::read_link(&file_to).ok())
                .flatten();
            Ok((
                item_from_entry(file_from, from_name, from_metadata, sizes),
                item_from_entry(file_to, to_name, to_metadata, sizes),
                from_link_target,
                to_link_target,
            ))
        })
        .await;
        if controller.check().await.is_err() {
            return ReplaceResult::Cancel;
        }
        match prepared {
            Ok(items) => items,
            Err(err) => Err(wrap_compio_spawn_error(err).to_string()),
        }
    } else {
        let sizes = IconSizes::default();
        item_from_path(file_from, sizes)
            .and_then(|from| item_from_path(file_to, sizes).map(|to| (from, to, None, None)))
    };
    let (item_from, item_to, from_link_target, to_link_target) = match items {
        Ok((from, to, from_link_target, to_link_target)) => (
            Box::new(from),
            Box::new(to),
            from_link_target,
            to_link_target,
        ),
        Err(err) => {
            log::warn!("{err}");
            return ReplaceResult::Cancel;
        }
    };

    let (tx, mut rx) = mpsc::channel(1);
    let _ = msg_tx
        .lock()
        .await
        .send(Message::DialogPush(
            DialogPage::Replace {
                from: item_from,
                to: item_to,
                from_link_target,
                to_link_target,
                multiple,
                apply_to_all: false,
                conflict_count,
                tx,
            },
            Some(REPLACE_BUTTON_ID.clone()),
        ))
        .await;
    rx.recv().await.unwrap_or(ReplaceResult::Cancel)
}

fn get_directory_name(file_name: &str) -> &str {
    let name = strip_archive_extension(file_name);
    // "..zip" would leave a name that stands for the folder it is in, or its parent
    if matches!(name, "" | "." | "..") {
        file_name
    } else {
        name
    }
}

fn strip_archive_extension(file_name: &str) -> &str {
    // TODO: Chain with COMPOUND_EXTENSIONS once more formats are supported
    for ext in crate::archive::SUPPORTED_EXTENSIONS {
        if let Some(stripped) = file_name.strip_suffix(ext) {
            return stripped;
        }
    }
    // An archive recognized by its content can have any extension. Drop it, so the folder is not
    // named like the file itself; a number as in "release-1.2" is part of the name.
    let path = Path::new(file_name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) if ext.as_encoded_bytes().iter().any(u8::is_ascii_alphabetic) => {
            stem.to_str().unwrap_or(file_name)
        }
        _ => file_name,
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReplaceResult {
    Replace(bool),
    KeepBoth(bool),
    Skip(bool),
    Cancel,
}

async fn copy_or_move(
    paths: Vec<PathBuf>,
    to: PathBuf,
    method: Method,
    verify: bool,
    msg_tx: &Arc<TokioMutex<Sender<Message>>>,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    let msg_tx = msg_tx.clone();
    let controller_c = controller.clone();

    compio::runtime::spawn(async move {
        let controller = controller_c;
        log::info!(
            "{} {:?} to {}",
            match method {
                Method::Copy => "Copy",
                Method::Move { .. } => "Move",
            },
            paths,
            to.display()
        );

        let context = Context::new(controller.clone()).with_verify(verify);
        let (context, from_to_pairs) = match method {
            Method::Move { cross_device_copy } => {
                controller
                    .check()
                    .await
                    .map_err(|state| OperationError::from_state(state, &controller))?;
                // Moving a folder first would leave the selected items inside it missing.
                if let Some(message) = overlapping_move(&paths, &to, cross_device_copy) {
                    return Err(OperationError::from_err(message, &controller));
                }
                // A favorite can stop being a directory. Inspect its type without opening it.
                let metadata = compio::fs::metadata(&to).await;
                controller
                    .check()
                    .await
                    .map_err(|state| OperationError::from_state(state, &controller))?;
                let not_a_directory = match metadata {
                    Ok(metadata) => !metadata.is_dir(),
                    Err(err) => err.kind() == io::ErrorKind::NotADirectory,
                };
                if not_a_directory {
                    return Err(OperationError::from_err(
                        format!("invalid move destination {}: not a directory", to.display()),
                        &controller,
                    ));
                }
                let mut destinations = MoveDestinations::default();
                let pairs = destinations.plan(paths, &to, &controller).await?;
                let (renamed, pending) =
                    rename_move_items(pairs, &mut destinations, &controller, rename_item).await?;
                (
                    context
                        .with_renamed(renamed)
                        .with_move_destinations(destinations),
                    pending,
                )
            }
            Method::Copy => (
                context.with_recovery(copy_checkpoint::store_for(&to)),
                destination_pairs(paths, &to),
            ),
        };

        let mut context = report_to(context, &controller, msg_tx);

        context
            .recursive_copy_or_move(from_to_pairs, method)
            .await?;

        Result::<OperationSelection, OperationError>::Ok(context.op_sel)
    })
    .await
    .map_err(wrap_compio_spawn_error)?
}

/// Describe the first item of a move to `to` that is selected twice or lies inside another
/// selected folder, so that the whole move can be refused before anything changes. A drag
/// (`cross_device_copy`) keeps a folder on another device or mount than `to`, copying it, so
/// such a folder needs no refusal.
pub fn overlapping_move(paths: &[PathBuf], to: &Path, cross_device_copy: bool) -> Option<String> {
    let mut sorted: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    // Component order puts every path directly after the selected folders that contain it.
    sorted.sort_unstable();
    // Only a folder known to be on another device or mount than `to` is copied by a drag.
    let copied = |folder: &Path| {
        cross_device_copy
            && matches!(
                recursive::placement(
                    folder,
                    fs::symlink_metadata(folder).ok().as_ref(),
                    recursive::destination_device(to),
                    to,
                    cfg!(target_os = "linux"),
                ),
                recursive::Placement::OtherDevice | recursive::Placement::OtherMount
            )
    };
    sorted.windows(2).find_map(|pair| {
        let (folder, path) = (pair[0], pair[1]);
        if !path.starts_with(folder) || copied(folder) {
            None
        } else if path == folder {
            Some(fl!(
                "move-selected-twice",
                path = path.display().to_string()
            ))
        } else {
            Some(fl!(
                "move-selected-inside",
                path = path.display().to_string(),
                folder = folder.display().to_string()
            ))
        }
    })
}

/// Rename `from` to the name `to`, which was free, without replacing a file that has taken it
/// since.
async fn rename_item(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    compio::runtime::spawn_blocking(move || match destination::rename_new(&from, &to) {
        // Renaming a folder never replaces a file, so it needs no promise of the filesystem
        Err(err)
            if err.kind() == io::ErrorKind::Unsupported
                && fs::symlink_metadata(&from).is_ok_and(|item| item.is_dir()) =>
        {
            fs::rename(&from, &to)
        }
        result => result,
    })
    .await
    .map_err(|_| io::Error::other("renaming stopped"))?
}

async fn rename_move_items(
    pairs: Vec<(PathBuf, PathBuf)>,
    destinations: &mut MoveDestinations,
    controller: &Controller,
    rename: impl AsyncFn(&Path, &Path) -> io::Result<()>,
) -> Result<(u64, Vec<(PathBuf, PathBuf)>), OperationError> {
    let total = pairs.len() as u64;
    let mut renamed = 0;
    let mut pending = Vec::new();
    let mut pairs = pairs.into_iter();
    while let Some((from, mut to)) = pairs.next() {
        controller
            .check()
            .await
            .map_err(|state| OperationError::from_state(state, controller))?;
        if from == to {
            continue;
        }
        // Wait for the previous rename before checking this name. Some aliases (such as
        // VFAT short names) only become resolvable once the previous item is in place.
        if let Some(free) = destinations.redirect(&from, &to, controller).await? {
            to = free;
        }
        if !matches!(compio::fs::symlink_metadata(&to).await, Err(err) if err.kind() == io::ErrorKind::NotFound)
        {
            pending.push((from, to));
            continue;
        }
        controller
            .check()
            .await
            .map_err(|state| OperationError::from_state(state, controller))?;

        match destination::acknowledge(Stage::Publish, &to, rename(&from, &to).await) {
            Ok(()) => {
                log::info!("renamed {} to {}", from.display(), to.display());
                destinations.record_completed(&from, &to);
                renamed += 1;
                // A rename moves the whole item, without walking it to count bytes.
                controller.set_files(renamed, total, Some(from));
                controller
                    .check()
                    .await
                    .map_err(|state| OperationError::from_state(state, controller))?;
                if pairs.len() != 0 || !pending.is_empty() {
                    destinations.delivered(&to, controller).await?;
                }
            }
            Err(err) if destination::unanswered(&err) => {
                // This item may already be in place, and no other rename is in flight.
                return Err(destination::unconfirmed(
                    &to,
                    &err.to_string(),
                    Some(&from),
                    destinations.last_completed(),
                    controller,
                ));
            }
            Err(err) => {
                log::info!(
                    "failed to rename {} to {}, fallback to recursive move: {err}",
                    from.display(),
                    to.display()
                );
                pending.push((from, to));
            }
        }
    }
    Ok((renamed, pending))
}

/// Let a copy or move report its progress and ask about conflicts.
fn report_to(
    context: Context,
    controller: &Controller,
    msg_tx: Arc<TokioMutex<Sender<Message>>>,
) -> Context {
    let controller = controller.clone();
    context
        .on_progress(report_progress(controller.clone()))
        .on_replace_with_metadata(move |op, conflict_count, metadata| {
            let msg_tx = msg_tx.clone();
            Box::pin(handle_replace(
                msg_tx,
                op.from.clone(),
                op.to.clone(),
                true,
                conflict_count,
                metadata,
                controller.clone(),
            ))
        })
}

/// Why the interrupted copy of `source` to `destination` was not continued, and what to do.
fn resume_failure(err: &io::Error, source: &Path, destination: &Path) -> String {
    let path = destination.display().to_string();
    if let Some(folder) = destination.parent()
        && !folder.is_dir()
    {
        let folder = folder.display().to_string();
        let missing = fl!("destination-folder-missing", path = folder);
        return format!("{missing}\n{}", fl!("reconnect-and-resume"));
    }
    if fs::symlink_metadata(source).is_err() {
        let source = source.display().to_string();
        let missing = fl!("copy-source-unavailable", path = source);
        return format!("{missing}\n{}", fl!("reconnect-and-resume"));
    }
    if err
        .get_ref()
        .is_some_and(|cause| cause.is::<copy_checkpoint::Restart>())
    {
        // The only restart for something missing is that of the partial file
        if err.kind() == io::ErrorKind::NotFound {
            fl!("copy-partial-gone", path = path)
        } else {
            fl!("copy-must-restart", path = path, reason = err.to_string())
        }
    } else if destination::disconnected(err) {
        format!("{err}\n{}", fl!("reconnect-and-resume"))
    } else if err.kind() == io::ErrorKind::AlreadyExists {
        fl!("copy-name-taken", path = path)
    } else {
        err.to_string()
    }
}

/// Continue the interrupted copy of one file. Whatever stops it keeps its checkpoint, so that
/// it can be resumed again or discarded.
async fn resume_copy(
    record: PathBuf,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    let running = controller.clone();
    // The comparison is not `Send`, as the future of an operation has to be
    let (source, destination) = compio::runtime::spawn(async move {
        let checkpoint = Checkpoint::load(&record)?;
        let size = checkpoint.size();
        let source = checkpoint.source().to_path_buf();
        let destination = checkpoint.destination().to_path_buf();
        let report = {
            let (controller, source) = (running.clone(), source.clone());
            move |bytes: u64| {
                controller.set_snapshot(ProgressSnapshot {
                    bytes_done: bytes,
                    total_bytes: Some(size),
                    files_done: 0,
                    total_files: Some(1),
                    current_path: Some(source.clone()),
                });
                controller.set_progress(bytes as f32 / size.max(1) as f32);
            }
        };
        copy_checkpoint::continue_copy(checkpoint, &running, report)
            .await
            .map_err(|err| io::Error::other(resume_failure(&err, &source, &destination)))?;
        io::Result::Ok((source, destination))
    })
    .await
    .map_err(wrap_compio_spawn_error)?
    .map_err(|err| OperationError::from_err(err, &controller))?;
    report_all_done(&controller);
    Ok(OperationSelection {
        ignored: vec![source],
        selected: vec![destination],
        ..OperationSelection::default()
    })
}

/// Continue the interrupted copy of several files. Its record stays until the copy is done.
async fn resume_tree(
    record: PathBuf,
    msg_tx: &Arc<TokioMutex<Sender<Message>>>,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    let msg_tx = msg_tx.clone();
    compio::runtime::spawn(async move {
        let tree =
            TreeRecord::open(&record).map_err(|err| OperationError::from_err(err, &controller))?;
        let items = tree.journal.items.clone();
        // Unmounting can leave an empty folder, which is not to be copied from or into
        if let Some(mount) = tree
            .journal
            .mounts
            .iter()
            .find(|mount| !destination::is_mount_point(mount))
        {
            let message = fl!("copy-not-connected", path = mount.display().to_string());
            return Err(OperationError::from_err(message, &controller));
        }
        if let Some((from, _)) = items
            .iter()
            .find(|(from, _)| fs::symlink_metadata(from).is_err())
        {
            let missing = fl!("copy-source-unavailable", path = from.display().to_string());
            let message = format!("{missing}\n{}", fl!("reconnect-and-resume"));
            return Err(OperationError::from_err(message, &controller));
        }
        // A destination folder that is gone, as on a drive that is not connected, is not
        // made again somewhere else
        if let Some(folder) = items
            .iter()
            .filter_map(|(_, to)| to.parent())
            .find(|folder| !folder.is_dir())
        {
            let missing = fl!(
                "destination-folder-missing",
                path = folder.display().to_string()
            );
            let message = format!("{missing}\n{}", fl!("reconnect-and-resume"));
            return Err(OperationError::from_err(message, &controller));
        }
        let context = Context::new(controller.clone())
            .with_verify(tree.journal.verify)
            .with_recovery(record.parent().map(Path::to_path_buf))
            .with_resumed(tree);
        let mut context = report_to(context, &controller, msg_tx);
        context.recursive_copy_or_move(items, Method::Copy).await?;
        Ok(context.op_sel)
    })
    .await
    .map_err(wrap_compio_spawn_error)?
}

/// Remove the partial data and the record of an interrupted copy, and nothing else.
async fn discard_copy(
    copy: InterruptedCopy,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    let left = compio::runtime::spawn_blocking(move || {
        if copy.tree.is_some() {
            return tree_checkpoint::discard(&copy.record);
        }
        match Checkpoint::load(&copy.record) {
            Ok(checkpoint) => checkpoint.discard_interrupted(),
            // Discarded or resumed elsewhere
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(wrap_compio_spawn_error)?
    .map_err(|err| OperationError::from_err(err, &controller))?;
    match left {
        Some(path) => {
            let message = fl!("temporary-left-behind", path = path.display().to_string());
            Err(OperationError::from_kind(
                OperationErrorType::LeftBehind(message),
                &controller,
            ))
        }
        None => Ok(OperationSelection::default()),
    }
}

/// Report the progress of a copy or move to the controller: counts of bytes and files, and
/// the fraction as bytes done of all bytes whenever the total is known.
///
/// When it is unknown or zero, the fraction counts finished ops with the share of the
/// current file. Items of a move that were renamed beforehand count as done files in the
/// snapshot, which then has no byte total since a rename does not tell sizes; the fraction only
/// follows the items that were walked.
fn report_progress(controller: Controller) -> impl recursive::OnProgress {
    move |op: &Op, progress: &Progress| {
        let snapshot = progress.snapshot(&op.from);
        let fraction = snapshot.bytes_fraction().unwrap_or_else(|| {
            let item_progress = match progress.total_bytes {
                Some(0) => 1.0,
                Some(total_bytes) => progress.current_bytes as f32 / total_bytes as f32,
                None => 0.0,
            };
            (item_progress + progress.current_ops as f32) / progress.total_ops as f32
        });
        controller.set_snapshot(snapshot);
        controller.set_progress(fraction);
    }
}

/// Bytes of an archive entry read at a time, between checks for pause and cancellation.
pub(crate) const ARCHIVE_CHUNK: usize = 128 * 1024;

/// Size of every path in `paths` that is a file, and zero for the others. Empty when the size of
/// any file cannot be read, as then no total is known.
fn file_sizes(
    paths: &[PathBuf],
    controller: &Controller,
) -> Result<Option<Vec<u64>>, OperationError> {
    let mut sizes = Vec::with_capacity(paths.len());
    for path in paths {
        checkpoint(controller)?;
        let Ok(meta) = fs::metadata(path) else {
            return Ok(None);
        };
        sizes.push(if meta.is_file() { meta.len() } else { 0 });
    }
    Ok(Some(sizes))
}

/// Report an archive being written: `files_done` of `total_files` entries are in, and `bytes_done`
/// of `total_bytes` of their contents when the sizes are known.
fn report_archive_progress(
    controller: &Controller,
    files_done: usize,
    total_files: usize,
    bytes_done: u64,
    total_bytes: Option<u64>,
    path: &Path,
) {
    controller.set_snapshot(ProgressSnapshot {
        bytes_done: if total_bytes.is_some() { bytes_done } else { 0 },
        total_bytes,
        files_done: files_done as u64,
        total_files: Some(total_files as u64),
        current_path: Some(path.to_path_buf()),
    });
}

/// Report that everything counted has been processed. What is left, such as saving to storage,
/// is shown as finishing.
pub(crate) fn report_all_done(controller: &Controller) {
    controller.update_snapshot(|snapshot| {
        if let Some(total) = snapshot.total_files {
            snapshot.files_done = total;
        }
        if let Some(total) = snapshot.total_bytes {
            snapshot.bytes_done = total;
        }
    });
}

pub const SYNC_BATCH: usize = 64;

/// Sync file descriptor wrappers to disk.
pub async fn sync_to_disk(fds: Vec<(compio::fs::File, PathBuf)>) -> Result<(), SyncError> {
    // Sync files and dirs to disk.
    // Each future is attempted to be driven to conclusion which is why the results are collected
    // rather than using try_collect(). try_collect() short circuits.
    let errors: Vec<_> = stream::iter(fds.into_iter().map(|(fd, path)| async move {
        // See write(2) which recommends fsync before closing to ensure write errors propagate.
        let synced = fd.sync_all().await;
        if let Err(e) = destination::acknowledge(Stage::Save, &path, synced) {
            return Some((e, path));
        }
        // close(2) is unlikely to fail after fsync.
        fd.close().await.err().map(|e| (e, path))
    }))
    .buffer_unordered(32)
    .filter_map(futures::future::ready)
    .collect()
    .await;

    if errors.is_empty() {
        Ok(())
    } else {
        Err(SyncError(errors.into_boxed_slice()))
    }
}

#[derive(Debug)]
pub struct SyncError(pub Box<[(io::Error, PathBuf)]>);

impl Display for SyncError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "failed to sync files to disk\n")?;
        for (e, path) in &self.0 {
            writeln!(f, "{e}: {path:?}")?;
        }

        Ok(())
    }
}

impl std::error::Error for SyncError {}

/// A copy into its own folder is numbered, as is a copy of another item with the same name.
fn destination_pairs(paths: Vec<PathBuf>, to: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut claimed = HashSet::new();
    paths
        .into_iter()
        .filter_map(|from| {
            //TODO: how to handle from missing file name?
            let mut target = to.join(from.file_name()?);
            if from.parent() == Some(to) || claimed.contains(&target) {
                target = unique_path(&from, to, |path| {
                    claimed.contains(path) || matches!(path.try_exists(), Ok(true))
                });
            }
            claimed.insert(target.clone());
            Some((from, target))
        })
        .collect()
}

pub fn copy_unique_path(from: &Path, to: &Path) -> PathBuf {
    unique_path(from, to, |path| matches!(path.try_exists(), Ok(true)))
}

/// The name of `from` inside `to`, numbered until `taken` says it is free.
fn unique_path(from: &Path, to: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    if from.file_name().is_none() {
        return to.to_owned();
    }
    unique_paths(from, to, from.is_dir())
        .map(longest_accepted)
        .find(|path| !taken(path))
        .expect("numbered names")
}

/// The first of `spellings` that the drive does not call too long. If it calls all of them that,
/// the longest, for the operation to report.
fn longest_accepted(mut spellings: impl Iterator<Item = PathBuf>) -> PathBuf {
    let too_long = |path: &PathBuf| matches!(path.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::InvalidFilename);
    let longest = spellings.next().expect("a spelling");
    if !too_long(&longest) {
        return longest;
    }
    spellings.find(|path| !too_long(path)).unwrap_or(longest)
}

/// The name of `from` inside `to`, then numbered ones. Each comes in one or more spellings, the
/// longest first. Drives differ in how long a name may be and in how they count it, so whoever
/// looks a spelling up and hears that it is too long goes on to the next.
fn unique_paths<'a>(
    from: &'a Path,
    to: &'a Path,
    is_dir: bool,
) -> impl Iterator<Item = impl Iterator<Item = PathBuf>> + 'a {
    const COMPOUND_EXTENSIONS: &[&str] = &[
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz",
        ".tar.lzma",
        ".tar.sz",
        ".tar.lzo",
        ".tar.br",
        ".tar.Z",
        ".tar.pz",
    ];

    let file_name = from.file_name().unwrap_or_default();
    // Names that are not UTF-8 are numbered too, as bytes
    let compound = file_name.to_str().and_then(|name| {
        COMPOUND_EXTENSIONS
            .iter()
            .find_map(|ext| Some((name.strip_suffix(ext)?, &ext[1..])))
    });
    let (stem, ext): (OsString, Option<&OsStr>) = if is_dir {
        (file_name.to_owned(), None)
    } else if let Some((stem, ext)) = compound {
        (stem.into(), Some(OsStr::new(ext)))
    } else {
        match from.file_stem() {
            Some(stem) => (stem.to_owned(), from.extension()),
            None => (file_name.to_owned(), None),
        }
    };

    (0..).map(move |n| {
        // The name itself comes first, as it is
        let mut number = OsString::new();
        let (mut start, mut tail) = (file_name.to_owned(), OsString::new());
        if n > 0 {
            number.push(format!(" ({} {n})", fl!("copy_noun")));
            start.clone_from(&stem);
            tail.clone_from(&number);
            if let Some(ext) = ext {
                tail.push(".");
                tail.push(ext);
            }
        }
        // A numbered name gets shorter by giving up the end of its stem. If even an empty stem
        // leaves no room for the extension, what follows the dot is only the end of a long name,
        // and the whole name is cut instead
        std::iter::successors(
            Some((start, tail)),
            move |(start, tail)| match without_last_char(start) {
                Some(start) => Some((start.to_owned(), tail.clone())),
                None => (*tail != number).then(|| (file_name.to_owned(), number.clone())),
            },
        )
        .map(|(mut name, tail)| {
            name.push(tail);
            name
        })
        // FAT looks up a name it cannot store without complaint. No drive takes more than 255
        // UTF-16 units, so longer ones are not offered
        .filter(move |name| n == 0 || name.to_string_lossy().encode_utf16().count() <= 255)
        .take(if n == 0 { 1 } else { usize::MAX })
        .map(move |name| to.join(name))
    })
}

/// `name` without its last character, or without its last byte where that is not part of one.
fn without_last_char(name: &OsStr) -> Option<&OsStr> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = name.as_bytes();
    let end = bytes.utf8_chunks().last()?;
    let cut = match end.valid().chars().next_back() {
        Some(last) if end.invalid().is_empty() => last.len_utf8(),
        _ => 1,
    };
    Some(OsStr::from_bytes(&bytes[..bytes.len() - cut]))
}

/// Create a hidden, uniquely named staging file in `dir` (mode `0666` minus the umask, like a
/// normal file creation).
/// Rename `from` to `to`, failing with `AlreadyExists` if another item has that name.
fn rename_keeping_others(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let taken = || io::Error::from_raw_os_error(libc::EEXIST);
    match destination::rename_new(from, to) {
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            if fs::symlink_metadata(to).is_ok() {
                return Err(taken());
            }
            fs::rename(from, to)
        }
        // Where names differ only by case and the filesystem ignores case, `to` names `from`
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let (old, new) = (fs::symlink_metadata(from)?, fs::symlink_metadata(to)?);
            if (old.dev(), old.ino()) != (new.dev(), new.ino()) {
                return Err(err);
            }
            fs::rename(from, to)
        }
        renamed => renamed,
    }
}

fn create_staging_file(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    destination::reach(Stage::Create, dir)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".astrofarer-archive-").suffix(".part");
    use std::os::unix::fs::PermissionsExt;
    builder.permissions(fs::Permissions::from_mode(0o666));
    builder.tempfile_in(dir)
}

/// Writes a tar.gz archive. The checks are on the uncompressed side: `tar` copies a whole file in
/// one call, and well compressed data seldom reaches the output.
type TgzBuilder<W> = tar::Builder<Controlled<flate2::write::GzEncoder<io::BufWriter<W>>>>;

fn tgz_builder<W: io::Write>(
    writer: W,
    level: CompressionLevel,
    controller: Controller,
) -> TgzBuilder<W> {
    let level = flate2::Compression::new(level.deflate_level());
    tar::Builder::new(Controlled::new(
        flate2::write::GzEncoder::new(io::BufWriter::new(writer), level),
        controller,
    ))
}

/// Finish a tar.gz archive, reporting errors from the tar trailer, the gzip trailer and the
/// final flush, and return the underlying writer.
fn finish_tgz<W: io::Write>(archive: TgzBuilder<W>) -> io::Result<W> {
    archive
        .into_inner()?
        .into_inner()
        .finish()?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)
}

/// Writes a tar.zst archive. The checks are on the uncompressed side, as for tar.gz. The frame
/// carries a checksum of the content, which is what lets a test notice damaged data.
type TarZstBuilder<W> =
    tar::Builder<Controlled<zstd::stream::write::Encoder<'static, io::BufWriter<W>>>>;

/// With more than one of `threads`, the first write starts that many zstd workers. They only
/// compress: the calling thread still writes the archive, and the workers are joined when the
/// encoder is finished or dropped.
fn tar_zst_builder<W: io::Write>(
    writer: W,
    threads: CompressionThreads,
    controller: Controller,
) -> io::Result<TarZstBuilder<W>> {
    let mut encoder = zstd::stream::write::Encoder::new(
        io::BufWriter::new(writer),
        zstd::DEFAULT_COMPRESSION_LEVEL,
    )?;
    encoder.include_checksum(true)?;
    encoder.multithread(threads.zstd_workers())?;
    Ok(tar::Builder::new(Controlled::new(encoder, controller)))
}

/// Finish a tar.zst archive, reporting errors from the tar trailer, the end of the zstd frame and
/// the final flush, and return the underlying writer.
fn finish_tar_zst<W: io::Write>(archive: TarZstBuilder<W>) -> io::Result<W> {
    archive
        .into_inner()?
        .into_inner()
        .finish()?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)
}

/// Adds `path` to the TAR `archive` as `name`, whatever bytes that is made of.
fn append_path<W: io::Write>(
    archive: &mut tar::Builder<W>,
    path: &Path,
    name: &Path,
) -> io::Result<()> {
    let bytes = name.as_os_str().as_encoded_bytes();
    let mut header = tar::Header::new_gnu();
    if name.to_str().is_some() || bytes.len() <= header.as_old().name.len() {
        return archive.append_path_with_name(path, name);
    }
    // A longer name goes into an entry of its own, ahead of the one it names. `tar` writes that
    // itself only if the name starts as Unicode text, which it also wants in the second header.
    let link_name = b"././@LongLink";
    header.as_old_mut().name[..link_name.len()].copy_from_slice(link_name);
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(bytes.len() as u64 + 1);
    header.set_cksum();
    archive.append(&header, bytes.chain(&[0][..]))?;
    // Readers take the name from the entry above, not this one
    archive.append_path_with_name(path, "long-name")
}

/// Adds each of `paths`, named relative to `base`, to the TAR `archive`.
fn append_paths<W: io::Write>(
    archive: &mut tar::Builder<W>,
    paths: &[PathBuf],
    base: &Path,
    controller: &Controller,
    failed: &dyn Fn(&dyn Display) -> OperationError,
) -> Result<(), OperationError> {
    let total_paths = paths.len();
    let sizes = file_sizes(paths, controller)?;
    let mut bytes_done = 0u64;
    let total_bytes = sizes.as_ref().map(|sizes| sizes.iter().sum());
    for (i, path) in paths.iter().enumerate() {
        checkpoint(controller)?;

        controller.set_progress((i as f32) / total_paths as f32);
        report_archive_progress(controller, i, total_paths, bytes_done, total_bytes, path);

        let relative_path = path
            .strip_prefix(base)
            .map_err(|e| OperationError::from_err(e, controller))?;
        append_path(archive, path, relative_path).map_err(|e| failed(&e))?;
        bytes_done += sizes.as_ref().map_or(0, |sizes| sizes[i]);
    }
    report_all_done(controller);
    Ok(())
}

/// Finish a zip archive, reporting errors from the central directory and the final flush, and
/// return the underlying writer.
fn finish_zip<W: io::Write + io::Seek>(archive: zip::ZipWriter<io::BufWriter<W>>) -> io::Result<W> {
    archive
        .finish()
        .map_err(io::Error::other)?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)
}

/// Why an archive cannot be written to `to`: something already has that name.
fn archive_exists_message(to: &Path) -> String {
    fl!("archive-already-exists", name = file_name(to))
}

/// Remove the staging file of an archive that will not be published.
fn remove_staging_file(staging: tempfile::NamedTempFile) -> io::Result<()> {
    if let Err(err) = destination::connected(staging.path()) {
        // Dropping it would try again, which a lost destination cannot do either
        let _ = staging.keep();
        return Err(err);
    }
    staging.close()
}

/// `error`, after removing the staging file it leaves unpublished.
fn discard_staging_file(staging: tempfile::NamedTempFile, error: OperationError) -> OperationError {
    let path = staging.path().to_path_buf();
    destination::discarded(error, &path, remove_staging_file(staging))
}

/// Move a completed staging file to `to`. Fails, removing the staging file, if anything has that
/// name by now; an existing file is never replaced.
fn publish_staging_file(
    staging: tempfile::NamedTempFile,
    to: &Path,
    controller: &Controller,
) -> Result<(), OperationError> {
    let published = match destination::reach(Stage::Publish, to) {
        Ok(()) => staging
            .persist_noclobber(to)
            .map_err(|err| (err.error, err.file)),
        Err(err) => Err((err, staging)),
    };
    let Err((cause, staging)) = published else {
        return Ok(());
    };
    let error = if cause.kind() == io::ErrorKind::AlreadyExists {
        OperationError::from_err(archive_exists_message(to), controller)
    } else {
        Stage::Publish.error(to, &cause, controller)
    };
    Err(discard_staging_file(staging, error))
}

/// Writes the archive of `paths` into `file`, its staging file, and saves it to storage. A failure
/// of that file is reported as one of the destination `to`; the sources are only read.
#[allow(clippy::too_many_arguments)]
fn write_archive(
    file: StagedFile,
    to: &Path,
    paths: &[PathBuf],
    base: &Path,
    archive_type: ArchiveType,
    level: CompressionLevel,
    threads: CompressionThreads,
    password: &Option<String>,
    controller: &Controller,
) -> Result<(), OperationError> {
    let written = FirstError::default();
    let output = Recorded::new(file, written.clone());
    // An archive library can read a source and write the archive in one call
    let failed = |e: &dyn Display| match written.get() {
        Some(cause) => Stage::Write.error(to, cause, controller),
        None => OperationError::from_err(e, controller),
    };

    match archive_type {
        ArchiveType::Tgz => {
            let mut archive = tgz_builder(output, level, controller.clone());
            append_paths(&mut archive, paths, base, controller, &failed)?;
            let file = finish_tgz(archive).map_err(|e| failed(&e))?;
            file.get_ref()
                .sync()
                .map_err(|e| Stage::Save.error(to, &e, controller))?;
        }
        ArchiveType::TarZst => {
            let mut archive =
                tar_zst_builder(output, threads, controller.clone()).map_err(|e| failed(&e))?;
            append_paths(&mut archive, paths, base, controller, &failed)?;
            let file = finish_tar_zst(archive).map_err(|e| failed(&e))?;
            file.get_ref()
                .sync()
                .map_err(|e| Stage::Save.error(to, &e, controller))?;
        }
        ArchiveType::Zip => {
            // ZIP names are text. Refuse the first that is not before compressing anything.
            let names = paths
                .iter()
                .map(|path| {
                    let name = path
                        .strip_prefix(base)
                        .map_err(|e| OperationError::from_err(e, controller))?;
                    name.to_str().ok_or_else(|| {
                        let name = name.to_string_lossy();
                        OperationError::from_err(
                            fl!("archive-zip-name", name = name.as_ref()),
                            controller,
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut archive = zip::ZipWriter::new(io::BufWriter::new(output));

            let total_paths = paths.len();
            let sizes = file_sizes(paths, controller)?;
            let mut bytes_done = 0u64;
            let total_bytes = sizes.as_ref().map(|sizes| sizes.iter().sum());
            let mut buffer = vec![0; ARCHIVE_CHUNK];
            for (i, (path, relative_path)) in paths.iter().zip(names).enumerate() {
                checkpoint(controller)?;

                controller.set_progress((i as f32) / total_paths as f32);
                report_archive_progress(controller, i, total_paths, bytes_done, total_bytes, path);

                let mut zip_options = zip::write::SimpleFileOptions::default();
                if password.is_some() {
                    zip_options =
                        zip_options.with_aes_encryption(Aes256, password.as_deref().unwrap());
                }
                let mut file =
                    fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
                let metadata = file
                    .metadata()
                    .map_err(|e| OperationError::from_err(e, controller))?;

                if let Ok(modified) = metadata.modified()
                    && let Some(last_modified) = archive::system_time_to_zip_date_time(modified)
                {
                    zip_options = zip_options.last_modified_time(last_modified);
                }

                use std::os::unix::fs::MetadataExt;
                let mode = metadata.mode();
                zip_options = zip_options.unix_permissions(mode);

                if path.is_file() {
                    let total = metadata.len();
                    if total >= 4 * 1024 * 1024 * 1024 {
                        // The large file option must be enabled for files above 4 GiB
                        zip_options = zip_options.large_file(true);
                    }
                    // Directories are stored, and a stored entry takes no level
                    zip_options = zip_options
                        .compression_method(zip::CompressionMethod::Deflated)
                        .compression_level(Some(i64::from(level.deflate_level())));
                    archive
                        .start_file(relative_path, zip_options)
                        .map_err(|e| failed(&e))?;
                    let mut current = 0;
                    loop {
                        checkpoint(controller)?;

                        let count = file
                            .read(&mut buffer)
                            .map_err(|e| OperationError::from_err(e, controller))?;
                        if count == 0 {
                            break;
                        }
                        archive
                            .write_all(&buffer[..count])
                            .map_err(|e| failed(&e))?;
                        current += count;

                        let file_progress = current as f32 / total as f32;
                        let total_progress = (i as f32 + file_progress) / total_paths as f32;
                        controller.set_progress(total_progress);
                        // The file may grow while it is read; its listed
                        // size keeps the count within the total.
                        let listed = sizes.as_ref().map_or(0, |s| s[i]);
                        report_archive_progress(
                            controller,
                            i,
                            total_paths,
                            bytes_done + (current as u64).min(listed),
                            total_bytes,
                            path,
                        );
                    }
                } else {
                    archive
                        .add_directory(relative_path, zip_options)
                        .map_err(|e| failed(&e))?;
                }
                bytes_done += sizes.as_ref().map_or(0, |sizes| sizes[i]);
            }
            report_all_done(controller);

            let file = finish_zip(archive).map_err(|e| failed(&e))?;
            file.get_ref()
                .sync()
                .map_err(|e| Stage::Save.error(to, &e, controller))?;
        }
    }

    Ok(())
}

/// The deepest folder holding every selected root. Archive entry names are relative to it, so
/// they do not depend on where the archive is written, and roots from different folders cannot
/// end up with the same name.
fn archive_base(roots: &[PathBuf]) -> PathBuf {
    let mut parents = roots.iter().map(|root| root.parent().unwrap_or(root));
    let mut base = parents.next().map(Path::to_path_buf).unwrap_or_default();
    for parent in parents {
        while !parent.starts_with(&base) && base.pop() {}
    }
    base
}

/// An entry name, relative to `base`, that `paths` would add to an archive more than once.
fn duplicate_entry<'a>(paths: &'a [PathBuf], base: &Path) -> Option<&'a Path> {
    let mut names = HashSet::new();
    paths
        .iter()
        .filter_map(|path| path.strip_prefix(base).ok())
        .find(|name| !names.insert(*name))
}

fn file_name(path: &Path) -> Cow<'_, str> {
    path.file_name()
        .map_or_else(|| fl!("unknown-folder").into(), |x| x.to_string_lossy())
}

fn parent_name(path: &Path) -> Cow<'_, str> {
    let Some(parent) = path.parent() else {
        return fl!("unknown-folder").into();
    };

    file_name(parent)
}

/// Name of the first item, plus a count of the others when there are several.
fn item_label(paths: &[PathBuf]) -> String {
    let Some(first) = paths.first() else {
        return fl!("unknown-folder");
    };
    label_with_others(&file_name(first), paths.len())
}

fn trash_item_label(items: &[TrashItem]) -> String {
    let Some(first) = items.first() else {
        return fl!("unknown-folder");
    };
    label_with_others(&first.name.to_string_lossy(), items.len())
}

fn label_with_others(name: &str, count: usize) -> String {
    if count > 1 {
        let others = count - 1;
        fl!("item-and-others", name = name, others = others)
    } else {
        format!("\"{name}\"")
    }
}

fn paths_parent_name(paths: &[PathBuf]) -> Cow<'_, str> {
    let Some(first_path) = paths.first() else {
        return fl!("unknown-folder").into();
    };

    let Some(parent) = first_path.parent() else {
        return fl!("unknown-folder").into();
    };

    for path in paths {
        //TODO: is it possible to have different parents, and what should be returned?
        if path.parent() != Some(parent) {
            return fl!("unknown-folder").into();
        }
    }

    file_name(parent)
}

#[derive(Clone, Debug, Default)]
pub struct OperationSelection {
    // Paths to ignore if they are already selected
    pub ignored: Vec<PathBuf>,
    // Paths to select
    pub selected: Vec<PathBuf>,
    /// Copied files that were read back with the same content as their source
    pub verified: u64,
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub enum Operation {
    /// Compress files
    Compress {
        paths: Vec<PathBuf>,
        to: PathBuf,
        archive_type: ArchiveType,
        /// Ignored by tar.zst, which always uses the zstd default
        level: CompressionLevel,
        /// Only tar.zst compresses on several threads
        threads: CompressionThreads,
        password: Option<String>,
    },
    /// Copy items
    Copy {
        paths: Vec<PathBuf>,
        to: PathBuf,
        /// Compare each copy with its source
        verify: bool,
    },
    /// Move items to the trash
    Delete {
        paths: Vec<PathBuf>,
    },
    /// Remove the partial file and the record of an interrupted copy
    DiscardCopy(InterruptedCopy),
    /// Delete a path from the trash
    DeleteTrash {
        items: Vec<TrashItem>,
    },
    /// Empty the trash
    EmptyTrash,
    /// Uncompress files
    Extract {
        paths: Box<[PathBuf]>,
        to: PathBuf,
        password: Option<String>,
    },
    /// Move items
    Move {
        paths: Vec<PathBuf>,
        to: PathBuf,
        cross_device_copy: bool,
        /// Compare each file that has to be copied with its source, before removing it
        verify: bool,
    },
    NewFile {
        path: PathBuf,
    },
    NewFolder {
        path: PathBuf,
    },
    /// Create a file in `to` with the contents of a template, under a name not yet taken
    NewFromTemplate {
        template: PathBuf,
        to: PathBuf,
    },
    /// Permanently delete items, skipping the trash
    PermanentlyDelete {
        paths: Box<[PathBuf]>,
    },
    RemoveFromRecents {
        paths: Box<[PathBuf]>,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    /// Restore a path from the trash
    Restore {
        items: Vec<TrashItem>,
    },
    /// Continue an interrupted copy
    ResumeCopy(InterruptedCopy),
    /// Set executable and launch
    SetExecutableAndLaunch {
        path: PathBuf,
    },
    /// Set permissions
    SetPermissions {
        path: PathBuf,
        mode: u32,
    },
    /// Check an archive for damage without extracting it
    Verify {
        path: PathBuf,
        password: Option<String>,
    },
}

/// Shows whether a password is set without revealing it.
struct RedactedPassword<'a>(&'a Option<String>);

impl fmt::Debug for RedactedPassword<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Some(*)" } else { "None" })
    }
}

// Custom debug for Operation to hide archive passwords
impl fmt::Debug for Operation {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compress {
                paths,
                to,
                archive_type,
                level,
                threads,
                password,
            } => f
                .debug_struct("Compress")
                .field("paths", paths)
                .field("to", to)
                .field("archive_type", archive_type)
                .field("level", level)
                .field("threads", threads)
                .field("password", &RedactedPassword(password))
                .finish(),
            Self::Copy { paths, to, verify } => f
                .debug_struct("Copy")
                .field("paths", paths)
                .field("to", to)
                .field("verify", verify)
                .finish(),
            Self::Delete { paths } => f.debug_struct("Delete").field("paths", paths).finish(),
            Self::DeleteTrash { items } => {
                f.debug_struct("DeleteTrash").field("items", items).finish()
            }
            Self::DiscardCopy(copy) => f.debug_tuple("DiscardCopy").field(copy).finish(),
            Self::ResumeCopy(copy) => f.debug_tuple("ResumeCopy").field(copy).finish(),
            Self::EmptyTrash => f.write_str("EmptyTrash"),
            Self::Extract {
                paths,
                to,
                password,
            } => f
                .debug_struct("Extract")
                .field("paths", paths)
                .field("to", to)
                .field("password", &RedactedPassword(password))
                .finish(),
            Self::Move {
                paths,
                to,
                cross_device_copy,
                verify,
            } => f
                .debug_struct("Move")
                .field("paths", paths)
                .field("to", to)
                .field("cross_device_copy", cross_device_copy)
                .field("verify", verify)
                .finish(),
            Self::NewFile { path } => f.debug_struct("NewFile").field("path", path).finish(),
            Self::NewFolder { path } => f.debug_struct("NewFolder").field("path", path).finish(),
            Self::NewFromTemplate { template, to } => f
                .debug_struct("NewFromTemplate")
                .field("template", template)
                .field("to", to)
                .finish(),
            Self::PermanentlyDelete { paths } => f
                .debug_struct("PermanentlyDelete")
                .field("paths", paths)
                .finish(),
            Self::RemoveFromRecents { paths } => f
                .debug_struct("RemoveFromRecents")
                .field("paths", paths)
                .finish(),
            Self::Rename { from, to } => f
                .debug_struct("Rename")
                .field("from", from)
                .field("to", to)
                .finish(),
            Self::Restore { items } => f.debug_struct("Restore").field("items", items).finish(),
            Self::SetExecutableAndLaunch { path } => f
                .debug_struct("SetExecutableAndLaunch")
                .field("path", path)
                .finish(),
            Self::SetPermissions { path, mode } => f
                .debug_struct("SetPermissions")
                .field("path", path)
                .field("mode", mode)
                .finish(),
            Self::Verify { path, password } => f
                .debug_struct("Verify")
                .field("path", path)
                .field("password", &RedactedPassword(password))
                .finish(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum OperationErrorType {
    Generic(String),
    PasswordRequired,
    /// A failure or cancellation that could not remove its temporary data. The message names
    /// what remains, so it is shown even after a cancellation.
    LeftBehind(String),
    /// An archive test read the archive and found it damaged. Any other error leaves the test
    /// incomplete.
    Damaged(String),
    /// A move that does not know whether the destination is complete. The message asks what
    /// to check before retrying, so it is shown even after a cancellation.
    Unconfirmed(String),
}
#[derive(Clone, Debug)]
pub struct OperationError {
    pub kind: OperationErrorType,
}

impl OperationError {
    pub fn from_state(state: ControllerState, controller: &Controller) -> Self {
        let message = if state == ControllerState::Failed {
            controller.set_state(ControllerState::Failed);
            fl!("failed")
        } else {
            controller.cancel();
            fl!("cancelled")
        };

        Self {
            kind: OperationErrorType::Generic(message),
        }
    }

    pub fn from_err<T: ToString>(err: T, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);

        Self {
            kind: OperationErrorType::Generic(err.to_string()),
        }
    }

    pub fn from_kind(kind: OperationErrorType, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);
        Self { kind }
    }

    pub fn from_msg(m: impl Into<String>) -> Self {
        Self {
            kind: OperationErrorType::Generic(m.into()),
        }
    }
}

impl std::error::Error for OperationError {}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            OperationErrorType::Generic(s)
            | OperationErrorType::LeftBehind(s)
            | OperationErrorType::Damaged(s)
            | OperationErrorType::Unconfirmed(s) => s.fmt(f),
            OperationErrorType::PasswordRequired => f.write_str("Password required"),
        }
    }
}

impl Operation {
    pub fn pending_text(&self, ratio: f32, status: impl Into<ControllerStatus>) -> String {
        let percent = (ratio * 100.0) as i32;
        let status = status.into();
        let progress = || match status {
            ControllerStatus::Running => fl!("progress", percent = percent),
            ControllerStatus::Pausing => fl!("progress-pausing", percent = percent),
            ControllerStatus::Paused => fl!("progress-paused", percent = percent),
            ControllerStatus::Resuming => fl!("progress-resuming", percent = percent),
            ControllerStatus::Cancelled => fl!("progress-cancelled", percent = percent),
            ControllerStatus::Failed => fl!("progress-failed", percent = percent),
        };
        match self {
            Self::Compress { paths, to, .. } => fl!(
                "compressing",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Copy { paths, to, .. } => fl!(
                "copying",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Delete { paths } => fl!(
                "moving",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = fl!("trash"),
                progress = progress()
            ),
            Self::DeleteTrash { items } => {
                fl!("deleting", items = items.len(), progress = progress())
            }
            Self::EmptyTrash => fl!("emptying-trash", progress = progress()),
            Self::DiscardCopy(copy) => fl!(
                "discarding-copy",
                name = file_name(&copy.destination).into_owned()
            ),
            Self::ResumeCopy(copy) => fl!(
                "copying",
                items = copy.items(),
                from = parent_name(&copy.source),
                to = parent_name(&copy.destination),
                progress = progress()
            ),
            Self::Extract {
                paths,
                to,
                password: _,
            } => fl!(
                "extracting",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Move { paths, to, .. } => fl!(
                "moving",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::NewFile { path } => fl!(
                "creating",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFolder { path } => fl!(
                "creating",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFromTemplate { template, to } => fl!(
                "creating",
                name = file_name(template),
                parent = file_name(to)
            ),
            Self::PermanentlyDelete { paths } => fl!("permanently-deleting", items = paths.len()),
            Self::Rename { from, to } => {
                fl!("renaming", from = file_name(from), to = file_name(to))
            }
            Self::RemoveFromRecents { paths } => fl!("removing-from-recents", items = paths.len()),
            Self::Restore { items } => fl!("restoring", items = items.len(), progress = progress()),
            Self::SetExecutableAndLaunch { path } => {
                fl!("setting-executable-and-launching", name = file_name(path))
            }
            Self::SetPermissions { path, mode } => {
                fl!(
                    "setting-permissions",
                    name = file_name(path),
                    mode = format!("{:#03o}", mode)
                )
            }
            Self::Verify { path, .. } => {
                fl!("verifying", name = file_name(path), progress = progress())
            }
        }
    }

    /// For an archive or transfer job: what it does and on which items, and the word for the
    /// work while it runs. Other operations have none.
    pub fn job(&self) -> Option<(String, String)> {
        Some(match self {
            Self::Compress { paths, to, .. } => (
                fl!("job-compress", name = item_label(paths), to = file_name(to)),
                fl!("job-compressing"),
            ),
            Self::Copy { paths, to, verify } => (
                fl!("job-copy", name = item_label(paths), to = file_name(to)),
                if *verify {
                    fl!("job-copying-verifying")
                } else {
                    fl!("job-copying")
                },
            ),
            Self::ResumeCopy(copy) => (
                fl!(
                    "job-copy",
                    name = label_with_others(&file_name(&copy.destination), copy.items()),
                    to = parent_name(&copy.destination)
                ),
                if copy.verify {
                    fl!("job-copying-verifying")
                } else {
                    fl!("job-copying")
                },
            ),
            Self::Extract { paths, to, .. } => (
                fl!("job-extract", name = item_label(paths), to = file_name(to)),
                fl!("job-extracting"),
            ),
            Self::Move {
                paths, to, verify, ..
            } => (
                fl!("job-move", name = item_label(paths), to = file_name(to)),
                if *verify {
                    fl!("job-moving-verifying")
                } else {
                    fl!("job-moving")
                },
            ),
            Self::Verify { path, .. } => (
                fl!("job-test", name = label_with_others(&file_name(path), 1)),
                fl!("job-testing"),
            ),
            _ => return None,
        })
    }

    /// Short, translated description of a failed operation: what was attempted
    /// and on which item, without paths or option values.
    pub fn failed_text(&self) -> String {
        let name = match self {
            Self::Compress { paths, .. }
            | Self::Copy { paths, .. }
            | Self::Delete { paths }
            | Self::Move { paths, .. } => item_label(paths),
            Self::Extract { paths, .. }
            | Self::PermanentlyDelete { paths }
            | Self::RemoveFromRecents { paths } => item_label(paths),
            Self::DeleteTrash { items } => trash_item_label(items),
            Self::Restore { items } => trash_item_label(items),
            Self::EmptyTrash => String::new(),
            Self::NewFile { path }
            | Self::NewFolder { path }
            | Self::SetExecutableAndLaunch { path }
            | Self::SetPermissions { path, .. }
            | Self::Verify { path, .. } => label_with_others(&file_name(path), 1),
            Self::Rename { from, .. } => label_with_others(&file_name(from), 1),
            Self::NewFromTemplate { template, .. } => label_with_others(&file_name(template), 1),
            Self::DiscardCopy(copy) | Self::ResumeCopy(copy) => {
                label_with_others(&file_name(&copy.destination), copy.items())
            }
        };
        match self {
            Self::Compress { .. } => fl!("failed-compress", name = name),
            Self::Copy { .. } | Self::ResumeCopy(_) => fl!("failed-copy", name = name),
            Self::DiscardCopy(_) => fl!("failed-discard-copy", name = name),
            Self::Delete { .. } => fl!("failed-trash", name = name),
            Self::DeleteTrash { .. } | Self::PermanentlyDelete { .. } => {
                fl!("failed-delete", name = name)
            }
            Self::EmptyTrash => fl!("failed-empty-trash"),
            Self::Extract { .. } => fl!("failed-extract", name = name),
            Self::Move { .. } => fl!("failed-move", name = name),
            Self::NewFile { .. } | Self::NewFolder { .. } | Self::NewFromTemplate { .. } => {
                fl!("failed-create", name = name)
            }
            Self::RemoveFromRecents { .. } => fl!("failed-remove-from-recents", name = name),
            Self::Rename { .. } => fl!("failed-rename", name = name),
            Self::Restore { .. } => fl!("failed-restore", name = name),
            Self::SetExecutableAndLaunch { .. } => fl!("failed-launch", name = name),
            Self::SetPermissions { .. } => fl!("failed-set-permissions", name = name),
            Self::Verify { .. } => fl!("failed-verify", name = name),
        }
    }

    /// Dialog text for a failure: the action and item, then the cause.
    pub fn failed_message(&self, cause: &str) -> String {
        format!("{}\n{cause}", self.failed_text())
    }

    pub fn completed_text(&self) -> String {
        match self {
            Self::Compress { paths, to, .. } => fl!(
                "compressed",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Copy {
                paths,
                to,
                verify: true,
            } => fl!(
                "copied-verified",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Copy { paths, to, .. } => fl!(
                "copied",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Delete { paths } => fl!(
                "moved",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = fl!("trash")
            ),
            Self::DeleteTrash { items } => fl!("deleted", items = items.len()),
            Self::EmptyTrash => fl!("emptied-trash"),
            Self::DiscardCopy(copy) => fl!(
                "discarded-copy",
                name = file_name(&copy.destination).into_owned()
            ),
            Self::ResumeCopy(copy) if copy.verify => fl!(
                "copied-verified",
                items = copy.items(),
                from = parent_name(&copy.source),
                to = parent_name(&copy.destination)
            ),
            Self::ResumeCopy(copy) => fl!(
                "copied",
                items = copy.items(),
                from = parent_name(&copy.source),
                to = parent_name(&copy.destination)
            ),
            Self::Extract {
                paths,
                to,
                password: _,
            } => fl!(
                "extracted",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Move {
                paths,
                to,
                verify: true,
                ..
            } => fl!(
                "moved-verified",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Move { paths, to, .. } => fl!(
                "moved",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::NewFile { path } => fl!(
                "created",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFolder { path } => fl!(
                "created",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFromTemplate { template, to } => fl!(
                "created",
                name = file_name(template),
                parent = file_name(to)
            ),
            Self::PermanentlyDelete { paths } => fl!("permanently-deleted", items = paths.len()),
            Self::RemoveFromRecents { paths } => fl!("removed-from-recents", items = paths.len()),
            Self::Rename { from, to } => fl!("renamed", from = file_name(from), to = file_name(to)),
            Self::Restore { items } => fl!("restored", items = items.len()),
            Self::SetExecutableAndLaunch { path } => {
                fl!("set-executable-and-launched", name = file_name(path))
            }
            Self::SetPermissions { path, mode } => {
                fl!(
                    "set-permissions",
                    name = file_name(path),
                    mode = format!("{:#03o}", mode)
                )
            }
            Self::Verify { path, .. } => fl!("test-passed", name = file_name(path)),
        }
    }

    pub const fn show_progress_notification(&self) -> bool {
        match self {
            Self::Compress { .. }
            | Self::Copy { .. }
            | Self::Delete { .. }
            | Self::DeleteTrash { .. }
            | Self::EmptyTrash
            | Self::Extract { .. }
            | Self::Move { .. }
            | Self::PermanentlyDelete { .. }
            | Self::Restore { .. }
            | Self::ResumeCopy(_)
            | Self::Verify { .. } => true,
            Self::DiscardCopy(_)
            | Self::NewFile { .. }
            | Self::NewFolder { .. }
            | Self::NewFromTemplate { .. }
            | Self::RemoveFromRecents { .. }
            | Self::Rename { .. }
            | Self::SetExecutableAndLaunch { .. }
            | Self::SetPermissions { .. } => false,
        }
    }

    pub fn toast(&self) -> Option<String> {
        match self {
            Self::Compress { .. } => Some(self.completed_text()),
            Self::Delete { .. } => Some(self.completed_text()),
            Self::Extract { .. } => Some(self.completed_text()),
            // Whoever asked for verification is told how it went
            Self::Copy { verify: true, .. } | Self::Move { verify: true, .. } => {
                Some(self.completed_text())
            }
            Self::ResumeCopy(copy) if copy.verify => Some(self.completed_text()),
            //TODO: more toasts
            _ => None,
        }
    }

    /// Keep the claim of verification only if some file was compared: a move that renamed or
    /// linked everything has copied nothing.
    pub fn report_verified(&mut self, files: u64) {
        if let Self::Copy { verify, .. } | Self::Move { verify, .. } = self {
            *verify &= files > 0;
        }
    }

    /// Perform the operation
    pub async fn perform(
        self,
        msg_tx: &Arc<TokioMutex<Sender<Message>>>,
        controller: Controller,
    ) -> Result<OperationSelection, OperationError> {
        let controller_clone = controller.clone();

        //TODO: IF ERROR, RETURN AN Operation THAT CAN UNDO THE CURRENT STATE
        let paths: Result<OperationSelection, OperationError> = match self {
            Self::Compress {
                paths,
                to,
                archive_type,
                level,
                threads,
                password,
            } => {
                let controller_c = controller.clone();
                compio::runtime::spawn_blocking(
                    move || -> Result<OperationSelection, OperationError> {
                        let controller = controller_c;
                        let Some(output_dir) = to.parent() else {
                            return Err(OperationError::from_err(
                                format!("path {} has no parent directory", to.display()),
                                &controller,
                            ));
                        };

                        // Report a taken name before reading any source. Publishing checks
                        // again, for a name taken while the archive is being written.
                        if to.symlink_metadata().is_ok() {
                            return Err(OperationError::from_err(
                                archive_exists_message(&to),
                                &controller,
                            ));
                        }

                        let ignored = paths.clone();
                        let base = archive_base(&paths);

                        let mut paths = paths;
                        for path in &paths.clone() {
                            if path.is_dir() {
                                let new_paths_it = WalkDir::new(path).into_iter();
                                for entry in new_paths_it.skip(1) {
                                    checkpoint(&controller)?;
                                    let entry = entry
                                        .map_err(|e| OperationError::from_err(e, &controller))?;
                                    paths.push(entry.into_path());
                                }
                            }
                        }

                        // A selected folder and an item inside it, or one item listed twice
                        if let Some(name) = duplicate_entry(&paths, &base) {
                            return Err(OperationError::from_err(
                                fl!("archive-duplicate-entry", name = name.to_string_lossy()),
                                &controller,
                            ));
                        }

                        // Write to a staging file next to the destination and only publish it
                        // once complete. An early return removes the partial archive, or names
                        // it if that fails.
                        let staging = create_staging_file(output_dir)
                            .map_err(|e| Stage::Create.error(&to, &e, &controller))?;
                        let written = StagedFile::open(&staging)
                            .map_err(|e| Stage::Create.error(&to, &e, &controller))
                            .and_then(|file| {
                                write_archive(
                                    file,
                                    &to,
                                    &paths,
                                    &base,
                                    archive_type,
                                    level,
                                    threads,
                                    &password,
                                    &controller,
                                )
                            })
                            // A cancellation that arrived while finishing still counts
                            .and_then(|()| checkpoint(&controller));
                        if let Err(error) = written {
                            return Err(discard_staging_file(staging, error));
                        }
                        publish_staging_file(staging, &to, &controller)?;
                        Ok(OperationSelection {
                            ignored,
                            selected: vec![to],
                            ..OperationSelection::default()
                        })
                    },
                )
                .await
                .map_err(wrap_compio_spawn_error)?
            }
            Self::Copy { paths, to, verify } => {
                copy_or_move(paths, to, Method::Copy, verify, msg_tx, controller).await
            }
            Self::DiscardCopy(copy) => discard_copy(copy, controller).await,
            Self::ResumeCopy(copy) if copy.tree.is_some() => {
                resume_tree(copy.record, msg_tx, controller).await
            }
            Self::ResumeCopy(copy) => resume_copy(copy.record, controller).await,
            Self::Delete { paths } => {
                let total = paths.len();
                for (i, path) in paths.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((i as f32) / (total as f32));
                    controller.set_files(i as u64, total as u64, Some(path.clone()));

                    compio::runtime::spawn_blocking(|| Trash::trash(path))
                        .await
                        .map_err(wrap_compio_spawn_error)?
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                }
                Ok(OperationSelection::default())
            }
            Self::DeleteTrash { items } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let count = items.len();
                    for (i, item) in items.into_iter().enumerate() {
                        futures::executor::block_on(async {
                            controller
                                .check()
                                .await
                                .map_err(|s| OperationError::from_state(s, &controller))
                        })?;

                        controller.set_progress(i as f32 / count as f32);
                        controller.set_files(
                            i as u64,
                            count as u64,
                            Some(item.original_path.clone()),
                        );

                        Trash::purge(item).map_err(|e| OperationError::from_err(e, &controller))?;
                    }
                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::EmptyTrash => {
                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let items =
                        Trash::list().map_err(|e| OperationError::from_err(e, &controller))?;
                    let count = items.len();
                    let mut errors: Vec<String> = Vec::new();

                    for (i, item) in items.into_iter().enumerate() {
                        futures::executor::block_on(async {
                            controller
                                .check()
                                .await
                                .map_err(|s| OperationError::from_state(s, &controller))
                        })?;

                        controller.set_files(
                            i as u64,
                            count as u64,
                            Some(item.original_path.clone()),
                        );

                        if let Err(e) = Trash::purge(item) {
                            errors.push(e);
                        }

                        controller.set_progress(i as f32 / count as f32);
                    }

                    if !errors.is_empty() {
                        log::warn!("Failed to purge {} items:", errors.len());
                        for e in &errors {
                            log::warn!("  - {e}");
                        }

                        return Err(OperationError::from_err(
                            format!(
                                "Failed to delete {} of {} items. Check log for details.",
                                errors.len(),
                                count
                            ),
                            &controller,
                        ));
                    }

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::Extract {
                paths,
                to,
                password,
            } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let op_sel = compio::runtime::spawn_blocking(move || {
                        let controller = controller_clone;
                        let total_paths = paths.len();
                        let mut op_sel = OperationSelection::default();
                        for (i, path) in paths.iter().enumerate() {
                            futures::executor::block_on(async {
                                controller
                                    .check()
                                    .await
                                    .map_err(|s| OperationError::from_state(s, &controller))
                            })?;

                            controller.set_progress((i as f32) / total_paths as f32);
                            // Counts of what is inside the archive are reported once it is
                            // opened, if it tells them.
                            controller.set_snapshot(ProgressSnapshot {
                                current_path: Some(path.clone()),
                                ..ProgressSnapshot::default()
                            });

                            if let Some(file_name) = path.file_name().and_then(|f| f.to_str()) {
                                // Each archive appears as soon as it is complete
                                let new_dir = extraction::into_new_folder(
                                    &to,
                                    get_directory_name(file_name),
                                    &controller,
                                    |dir| archive::extract(path, dir, &to, &password, &controller),
                                )?;

                                op_sel.ignored.push(path.clone());
                                op_sel.selected.push(new_dir);
                            }
                        }

                        Ok::<_, OperationError>(op_sel)
                    })
                    .await
                    .map_err(wrap_compio_spawn_error)??;

                    Ok::<_, OperationError>(op_sel)
                })
                .await
                .map_err(wrap_compio_spawn_error)?
            }
            Self::Move {
                paths,
                to,
                cross_device_copy,
                verify,
            } => {
                copy_or_move(
                    paths,
                    to,
                    Method::Move { cross_device_copy },
                    verify,
                    msg_tx,
                    controller,
                )
                .await
            }
            Self::NewFolder { path } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    compio::fs::create_dir(&path)
                        .await
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: Vec::new(),
                        selected: vec![path],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::NewFile { path } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    compio::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .await
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: Vec::new(),
                        selected: vec![path],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::NewFromTemplate { template, to } => {
                let controller = controller.clone();
                compio::runtime::spawn_blocking(move || {
                    let path = template::create(&template, &to, &controller)?;
                    Ok(OperationSelection {
                        ignored: Vec::new(),
                        selected: vec![path],
                        ..OperationSelection::default()
                    })
                })
                .await
                .map_err(wrap_compio_spawn_error)?
            }
            Self::PermanentlyDelete { paths } => {
                let total = paths.len();
                for (idx, path) in paths.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((idx as f32) / (total as f32));
                    controller.set_files(idx as u64, total as u64, Some(path.clone()));

                    tokio::task::spawn_blocking(|| {
                        if path.is_symlink() || path.is_file() {
                            fs::remove_file(path)
                        } else if path.is_dir() {
                            fs::remove_dir_all(path)
                        } else {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "File to delete is not symlink, file or directory",
                            ))
                        }
                    })
                    .await
                    .map_err(|e| OperationError::from_err(e, &controller))?
                    .map_err(|e| OperationError::from_err(e, &controller))?;
                }

                Ok(OperationSelection::default())
            }
            Self::RemoveFromRecents { paths } => {
                tokio::task::spawn_blocking(move || {
                    let path_refs = paths.iter().map(PathBuf::as_path).collect::<Box<[_]>>();
                    recently_used_xbel::remove_recently_used(&path_refs)
                })
                .await
                .map_err(|e| OperationError::from_err(e, &controller))?
                .map_err(|e| OperationError::from_err(e, &controller))?;

                Ok(OperationSelection::default())
            }
            Self::Rename { from, to } => {
                let controller_clone = controller.clone();

                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    let (old, new) = (from.clone(), to.clone());
                    compio::runtime::spawn_blocking(move || rename_keeping_others(&old, &new))
                        .await
                        .map_err(wrap_compio_spawn_error)?
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: vec![from],
                        selected: vec![to],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::Restore { items } => {
                let total = items.len();
                let mut paths = Vec::with_capacity(total);
                for (i, item) in items.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((i as f32) / (total as f32));
                    controller.set_files(i as u64, total as u64, Some(item.original_path.clone()));

                    paths.push(item.original_path.clone());

                    compio::runtime::spawn_blocking(|| Trash::restore(item))
                        .await
                        .map_err(wrap_compio_spawn_error)?
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                }
                Ok(OperationSelection {
                    ignored: Vec::new(),
                    selected: paths,
                    ..OperationSelection::default()
                })
            }
            Self::SetExecutableAndLaunch { path } => {
                controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &controller))?;

                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    use std::os::unix::fs::PermissionsExt;

                    let mut perms = fs::metadata(&path)
                        .map_err(|e| OperationError::from_err(e, &controller))?
                        .permissions();
                    let current_mode = perms.mode();
                    let new_mode = current_mode | 0o111;
                    perms.set_mode(new_mode);
                    fs::set_permissions(&path, perms)
                        .map_err(|e| OperationError::from_err(e, &controller))?;

                    let mut command = std::process::Command::new(path);
                    spawn_detached(&mut command)
                        .map_err(|e| OperationError::from_err(e, &controller))?;

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::SetPermissions { path, mode } => {
                controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &controller))?;

                let controller_clone = controller.clone();
                let path_clone = path.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let path = path_clone;
                    use std::os::unix::fs::PermissionsExt;
                    let perms = fs::Permissions::from_mode(mode);
                    fs::set_permissions(&path, perms)
                        .map_err(|e| OperationError::from_err(e, &controller))?;

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection {
                    ignored: Vec::new(),
                    selected: vec![path],
                    ..OperationSelection::default()
                })
            }
            Self::Verify { path, password } => {
                let controller = controller.clone();
                compio::runtime::spawn_blocking(move || {
                    checkpoint(&controller)?;
                    controller.set_snapshot(ProgressSnapshot {
                        current_path: Some(path.clone()),
                        ..ProgressSnapshot::default()
                    });
                    archive::verify(&path, &password, &controller)?;
                    // Nothing was changed, so the view and its selection stay as they are
                    Ok(OperationSelection::default())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
            }
        };

        controller_clone.set_progress(1.0);
        if paths.is_ok() {
            report_all_done(&controller_clone);
        }

        paths
    }
}

#[track_caller]
fn wrap_compio_spawn_error(err: JoinError) -> OperationError {
    log::error!(
        "compio runtime spawn failed: {}",
        std::backtrace::Backtrace::capture()
    );

    match err {
        JoinError::Panicked(e) => match e.downcast() {
            Ok(op_err) => *op_err,
            Err(_) => OperationError::from_msg("compio runtime spawn failed"),
        },
        JoinError::Cancelled => OperationError::from_msg("compio runtime spawn was cancelled"),
    }
}

#[cfg(all(test, unix))]
mod characterization;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use cosmic::iced::futures::channel::mpsc;
    use cosmic::iced::futures::{StreamExt, future};
    use log::debug;
    use tempfile::tempdir;
    use test_log::test;
    use tokio::sync;

    use super::{Controller, Operation, OperationError, OperationSelection, ReplaceResult};
    use crate::app::test_utils::{
        NAME_LEN, NUM_DIRS, NUM_FILES, NUM_HIDDEN, NUM_NESTED, empty_fs, filter_dirs, filter_files,
        simple_fs,
    };
    use crate::app::{ArchiveType, CompressionLevel, CompressionThreads};
    use crate::app::{DialogPage, Message};
    use crate::fl;

    /// A seekable sink that fails once `fail` is set, like a full disk or a file-size limit.
    #[derive(Debug)]
    struct FailingSink {
        data: io::Cursor<Vec<u8>>,
        fail: Rc<Cell<bool>>,
    }

    impl Write for FailingSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail.get() {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "size limit reached",
                ));
            }
            self.data.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl io::Seek for FailingSink {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.data.seek(pos)
        }
    }

    fn failing_sink() -> (FailingSink, Rc<Cell<bool>>) {
        let fail = Rc::new(Cell::new(false));
        let sink = FailingSink {
            data: io::Cursor::new(Vec::new()),
            fail: fail.clone(),
        };
        (sink, fail)
    }

    /// The payload is small enough to sit in the buffers until the archive is finished, so only
    /// the finishing step can notice that the sink starts refusing data.
    #[test]
    fn finishing_tgz_reports_write_errors() {
        let build = || {
            let (sink, fail) = failing_sink();
            let mut archive =
                super::tgz_builder(sink, CompressionLevel::default(), Controller::default());
            let mut header = tar::Header::new_gnu();
            header.set_size(5);
            header.set_cksum();
            archive
                .append_data(&mut header, "a.txt", &b"hello"[..])
                .unwrap();
            (archive, fail)
        };

        let (archive, _) = build();
        let finished = super::finish_tgz(archive).unwrap();
        assert!(finished.data.get_ref().starts_with(&[0x1f, 0x8b]));

        let (archive, fail) = build();
        fail.set(true);
        let err = super::finish_tgz(archive).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }

    #[test]
    fn finishing_tar_zst_reports_write_errors() {
        let build = || {
            let (sink, fail) = failing_sink();
            let mut archive =
                super::tar_zst_builder(sink, CompressionThreads::default(), Controller::default())
                    .unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_size(5);
            header.set_cksum();
            archive
                .append_data(&mut header, "a.txt", &b"hello"[..])
                .unwrap();
            (archive, fail)
        };

        let (archive, _) = build();
        let finished = super::finish_tar_zst(archive).unwrap();
        assert!(
            finished
                .data
                .get_ref()
                .starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        );

        let (archive, fail) = build();
        fail.set(true);
        let err = super::finish_tar_zst(archive).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }

    #[test]
    fn finishing_zip_reports_write_errors() {
        let build = || {
            let (sink, fail) = failing_sink();
            let mut archive = zip::ZipWriter::new(io::BufWriter::new(sink));
            archive
                .start_file("a.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"hello").unwrap();
            (archive, fail)
        };

        let (archive, _) = build();
        let finished = super::finish_zip(archive).unwrap();
        assert!(finished.data.get_ref().starts_with(b"PK"));

        let (archive, fail) = build();
        fail.set(true);
        assert!(super::finish_zip(archive).is_err());
    }

    /// Simple wrapper around `[Operation::Copy]`
    pub async fn operation_copy(
        paths: Vec<PathBuf>,
        to: PathBuf,
    ) -> Result<OperationSelection, OperationError> {
        let id = fastrand::u64(0..u64::MAX);
        let (tx, mut rx) = mpsc::channel(1);
        let paths_clone = paths.clone();
        let to_clone = to.clone();

        // Wrap this into its own future so that it may be polled concurerntly with the message handler.
        let handle_copy = async move {
            Operation::Copy {
                paths: paths_clone,
                to: to_clone,
                verify: false,
            }
            .perform(&sync::Mutex::new(tx).into(), Controller::default())
            .await
        };

        // Concurrently handling messages will prevent the mpsc channel from blocking when full.
        let handle_messages = async move {
            while let Some(msg) = rx.next().await {
                match msg {
                    Message::DialogPush(DialogPage::Replace { tx, .. }, _id_to_focus) => {
                        debug!("[{id}] Replace request");
                        tx.send(ReplaceResult::Cancel)
                            .await
                            .expect("Sending a response to a replace request should succeed");
                    }
                    _ => unreachable!(
                        "Only [ `Message::PendingProgress`, `Message::DialogPush(DialogPage::Replace)` ] are sent from operation"
                    ),
                }
            }
        };

        future::join(handle_messages, handle_copy).await.1
    }

    #[test(compio::test)]
    async fn copy_file_to_same_location() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, 0, 1, 0, NAME_LEN)?;
        let path = fs.path();

        // Get the first file from the first directory
        let first_dir = filter_dirs(path)?
            .next()
            .expect("Should have at least one directory");
        let first_file = filter_files(&first_dir)?
            .next()
            .expect("Should have at least one file");

        // Duplicate that file
        let base_name = first_file
            .file_name()
            .and_then(|name| name.to_str())
            .expect("File name exists and is valid");
        debug!(
            "Duplicating {} in {}",
            first_file.display(),
            first_dir.display()
        );
        operation_copy(vec![first_file.clone()], first_dir.clone())
            .await
            .expect("Copy operation should have succeeded");

        assert!(first_file.exists(), "Original file should still exist");
        let expected = first_dir.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
        assert!(expected.exists(), "File should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_file_with_extension_to_same_loc() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let base_name = "foo.txt";
        let base_path = path.join(base_name);
        File::create(&base_path)?;
        debug!("Duplicating {}", base_path.display());
        operation_copy(vec![base_path.clone()], path.to_owned())
            .await
            .expect("Copy operation should have succeeded");

        assert!(base_path.exists(), "Original file should still exist");
        let expected = path.join(format!("foo ({} 1).txt", fl!("copy_noun")));
        assert!(expected.exists(), "File should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_dir_to_same_location() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, 0, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // First directory path
        let first_dir = filter_dirs(path)?
            .next()
            .expect("Should have at least one directory");
        let base_name = first_dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("First directory exists and has a valid name");
        debug!("Duplicating directory {}", first_dir.display());
        operation_copy(vec![first_dir.clone()], path.to_owned())
            .await
            .expect("Copy operation should have succeeded");

        assert!(first_dir.exists(), "Original directory should still exist");
        let expected = path.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
        assert!(expected.exists(), "Directory should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copying_file_multiple_times_to_same_location() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let base_name = "cosmic";
        let base_path = path.join(base_name);
        File::create(&base_path)?;

        for i in 1..5 {
            debug!("Duplicating {}", base_path.display());
            operation_copy(vec![base_path.clone()], path.to_owned())
                .await
                .expect("Copy operation should have succeeded");
            assert!(base_path.exists(), "Original file should still exist");
            assert!(
                path.join(format!("{base_name} ({} {i})", fl!("copy_noun")))
                    .exists(),
                "File should have been duplicated (copy #{i})"
            );
        }

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_to_diff_dir_doesnt_dupe_files() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, NUM_HIDDEN, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        let (first_dir, second_dir) = {
            let mut dirs = filter_dirs(path)?;
            (
                dirs.next().expect("Should have at least two dirs"),
                dirs.next().expect("Should have at least two dirs"),
            )
        };
        let first_file = filter_files(&first_dir)?
            .next()
            .expect("Should have at least one file");
        // Both directories have a file with the same name.
        let base_name = first_file
            .file_name()
            .and_then(|name| name.to_str())
            .expect("File name exists and is valid");

        fs::write(&first_file, "from the first folder")?;
        fs::write(second_dir.join(base_name), "already in the second folder")?;

        debug!(
            "Copying {} to {}",
            first_file.display(),
            second_dir.display()
        );
        operation_copy(vec![first_file.clone()], second_dir.clone())
            .await
            .expect(concat!(
                "Copy operation should have been cancelled ",
                "because we're copying to different directories ",
                "without replacement"
            ));
        assert_eq!(
            fs::read_to_string(&first_file)?,
            "from the first folder",
            "First file should be unchanged"
        );
        assert_eq!(
            fs::read_to_string(second_dir.join(base_name))?,
            "already in the second folder",
            "Second file should not have been replaced"
        );

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_file_with_diff_name_to_diff_dir() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let dir_path = path.join("cosmic");
        fs::create_dir(&dir_path)?;
        let file_path = path.join("ferris");
        File::create(&file_path)?;
        let expected = dir_path.join("ferris");

        debug!("Copying {} to {}", file_path.display(), expected.display());
        operation_copy(vec![file_path.clone()], dir_path.clone())
            .await
            .expect("Copy operation should have succeeded");

        assert!(file_path.exists(), "Original file should still exist");
        assert!(expected.exists(), "File should have been copied");

        Ok(())
    }

    #[test(compio::test)]
    async fn extract_zip_with_files_and_symlink() -> Result<(), Box<dyn std::error::Error>> {
        let fs = tempdir()?;
        let archive_path = fs.path().join("archive.zip");
        let extract_dir = fs.path().join("archive");

        {
            let file = File::create(&archive_path)?;
            let mut archive = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();

            archive.add_directory("a/", options)?;
            archive.start_file("a/FileA", options)?;
            archive.write_all(b"a")?;
            archive.start_file("FileB", options)?;
            archive.write_all(b"b")?;
            archive.add_symlink("FileC", "a/FileA", options)?;
            archive.finish()?;
        }

        let (tx, _rx) = mpsc::channel(1);
        Operation::Extract {
            paths: Box::new([archive_path]),
            to: fs.path().to_path_buf(),
            password: None,
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await?;

        assert_eq!(fs::read_to_string(extract_dir.join("a/FileA"))?, "a");
        assert_eq!(fs::read_to_string(extract_dir.join("FileB"))?, "b");

        let link = extract_dir.join("FileC");
        assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
        assert_eq!(fs::read_link(&link)?, Path::new("a/FileA"));
        assert_eq!(fs::read_to_string(&link)?, "a");

        Ok(())
    }

    /// Every file and folder below `root`, with the contents of the files.
    fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
        walkdir::WalkDir::new(root)
            .min_depth(1)
            .into_iter()
            .map(|entry| {
                let entry = entry.unwrap();
                let contents = entry
                    .file_type()
                    .is_file()
                    .then(|| fs::read(entry.path()).unwrap());
                let name = entry.path().strip_prefix(root).unwrap().to_path_buf();
                (name, contents)
            })
            .collect()
    }

    /// A folder and a file with names that are not Unicode text, as old drives hold them. The
    /// long ones do not fit a TAR header, and some of them start with such a byte.
    fn names_that_are_not_unicode(root: &Path) -> io::Result<Vec<PathBuf>> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let name = |start: &[u8], length: usize| {
            let mut bytes = start.to_vec();
            bytes.resize(start.len() + length, b'x');
            OsString::from_vec(bytes)
        };
        let folder = root.join(name(b"\xc9t\xe9", 0));
        let empty = folder.join(name(b"\xf1", 150));
        fs::create_dir_all(&empty)?;
        fs::write(folder.join("plain.txt"), "plain")?;
        fs::write(folder.join(name(b"caf\xe9", 0)), "short")?;
        fs::write(folder.join(name(b"\xe9", 150)), "long")?;
        let file = root.join(name(b"\xfc", 120));
        fs::write(&file, "selected")?;
        Ok(vec![folder, file])
    }

    #[test(compio::test)]
    async fn tar_keeps_names_that_are_not_unicode() -> Result<(), Box<dyn std::error::Error>> {
        for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
            let fs = tempdir()?;
            let source = fs.path().join("source");
            fs::create_dir(&source)?;
            let paths = names_that_are_not_unicode(&source)?;
            let out = fs.path().join("out");
            fs::create_dir(&out)?;
            let archive = out.join(format!("names{}", archive_type.extension()));

            let (tx, _rx) = mpsc::channel(1);
            let msg_tx = std::sync::Arc::new(sync::Mutex::new(tx));
            let controller = Controller::default();
            Operation::Compress {
                paths,
                to: archive.clone(),
                archive_type,
                level: CompressionLevel::default(),
                threads: CompressionThreads::default(),
                password: None,
            }
            .perform(&msg_tx, controller.clone())
            .await?;

            let expected = tree(&source);
            let progress = controller.snapshot();
            assert_eq!(progress.total_files, Some(expected.len() as u64));
            assert_eq!(progress.files_done, expected.len() as u64);

            Operation::Extract {
                paths: Box::new([archive]),
                to: out.clone(),
                password: None,
            }
            .perform(&msg_tx, Controller::default())
            .await?;
            assert_eq!(tree(&out.join("names")), expected);
        }
        Ok(())
    }

    #[test(compio::test)]
    async fn zip_refuses_a_name_that_is_not_unicode() -> Result<(), Box<dyn std::error::Error>> {
        let fs = tempdir()?;
        let source = fs.path().join("source");
        fs::create_dir(&source)?;
        let mut paths = names_that_are_not_unicode(&source)?;
        let plain = source.join("first.txt");
        fs::write(&plain, "first")?;
        paths.insert(0, plain);
        let first = paths[1].file_name().unwrap().to_string_lossy().into_owned();
        let out = fs.path().join("out");
        fs::create_dir(&out)?;

        let (tx, _rx) = mpsc::channel(1);
        let error = Operation::Compress {
            paths,
            to: out.join("names.zip"),
            archive_type: ArchiveType::Zip,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: None,
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            fl!("archive-zip-name", name = first.as_str())
        );
        assert_eq!(fs::read_dir(&out)?.count(), 0);
        Ok(())
    }
}
