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
use std::time::SystemTime;
use tokio::sync::{Mutex as TokioMutex, mpsc};
use zip::AesMode::Aes256;

use crate::app::{DialogPage, Message, REPLACE_BUTTON_ID};
use crate::archive::{ArchiveType, CompressionLevel, CompressionThreads};
use crate::config::IconSizes;
use crate::item::{Item, item_from_entry, shown_name};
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

pub(crate) mod active_copy;
mod archive_items;
use self::archive_items::{ArchiveItem, Collected};

pub(crate) mod destination;
use self::destination::{FirstError, Recorded, Stage, StagedFile};

pub(crate) mod extraction;

mod move_destinations;
mod own_files;
use self::move_destinations::MoveDestinations;

pub mod queue;
mod tar_file;
mod template;

pub mod progress_text;
pub mod progress_view;

#[cfg(test)]
mod progress_evidence;
#[cfg(test)]
pub(crate) mod test_support;

use self::recursive::{Context, Method, Note, Op, OpFlow, Progress, with_note};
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
) -> Result<ReplaceResult, String> {
    let items = if let Some(to_metadata) = move_conflict {
        let prepared = compio::runtime::spawn_blocking(move || {
            let sizes = IconSizes::default();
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
                replace_item(file_from, from_metadata, sizes),
                replace_item(file_to, to_metadata, sizes),
                from_link_target,
                to_link_target,
            ))
        })
        .await;
        if controller.check().await.is_err() {
            return Ok(ReplaceResult::Cancel);
        }
        match prepared {
            Ok(items) => items,
            Err(err) => Err(wrap_compio_spawn_error(err).to_string()),
        }
    } else {
        let sizes = IconSizes::default();
        let item = |path: PathBuf| match fs::metadata(&path) {
            Ok(metadata) => Ok(replace_item(path, metadata, sizes)),
            Err(err) => Err(format!(
                "failed to read metadata for {}: {err}",
                path.display()
            )),
        };
        item(file_from).and_then(|from| item(file_to).map(|to| (from, to, None, None)))
    };
    let (item_from, item_to, from_link_target, to_link_target) = items?;

    let (tx, mut rx) = mpsc::channel(1);
    let _ = msg_tx
        .lock()
        .await
        .send(Message::DialogPush(
            DialogPage::Replace {
                from: Box::new(item_from),
                to: Box::new(item_to),
                from_link_target,
                to_link_target,
                multiple,
                apply_to_all: false,
                conflict_count,
                tx,
                controller,
            },
            Some(REPLACE_BUTTON_ID.clone()),
        ))
        .await;
    Ok(rx.recv().await.unwrap_or(ReplaceResult::Cancel))
}

/// One side of the Replace question.
fn replace_item(path: PathBuf, metadata: fs::Metadata, sizes: IconSizes) -> Item {
    let name = shown_name(&path);
    item_from_entry(path, name, metadata, sizes)
}

fn get_directory_name(file_name: &OsStr) -> &OsStr {
    let name = strip_archive_extension(file_name);
    // "..zip" would leave a name that stands for the folder it is in, or its parent
    if matches!(name.as_encoded_bytes(), b"" | b"." | b"..") {
        file_name
    } else {
        name
    }
}

fn strip_archive_extension(file_name: &OsStr) -> &OsStr {
    use std::os::unix::ffi::OsStrExt;

    // TODO: Chain with COMPOUND_EXTENSIONS once more formats are supported
    for ext in crate::archive::SUPPORTED_EXTENSIONS {
        if let Some(stripped) = file_name.as_bytes().strip_suffix(ext.as_bytes()) {
            return OsStr::from_bytes(stripped);
        }
    }
    // An archive recognized by its content can have any extension. Drop it, so the folder is not
    // named like the file itself; a number as in "release-1.2" is part of the name.
    let path = Path::new(file_name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) if ext.as_encoded_bytes().iter().any(u8::is_ascii_alphabetic) => {
            stem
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

        let mut refused = None;
        let mut context = Context::new(controller.clone()).with_verify(verify);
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
                let (renamed, pending) = match rename_move_items(
                    pairs,
                    &mut destinations,
                    &mut context.op_sel,
                    &controller,
                    rename_item,
                )
                .await
                {
                    Ok(result) => result,
                    Err(mut error) => {
                        error.selection = Some(Box::new(context.op_sel));
                        return Err(error);
                    }
                };
                refused = destinations.refused.take();
                (
                    context
                        .with_renamed(renamed)
                        .with_move_destinations(destinations),
                    pending,
                )
            }
            Method::Copy => (context, destination_pairs(paths, &to)),
        };

        let mut context = report_to(context, &controller, msg_tx);

        match context.recursive_copy_or_move(from_to_pairs, method).await {
            Ok(OpFlow::Cancelled) => Err(OperationError {
                selection: Some(Box::new(context.op_sel)),
                ..OperationError::from_state(ControllerState::Cancelled, &controller)
            }),
            Ok(_) => match refused {
                None => Ok(context.op_sel),
                Some(message) => Err(OperationError {
                    selection: Some(Box::new(context.op_sel)),
                    ..OperationError::from_err(message, &controller)
                }),
            },
            Err(mut error) => {
                error.selection = Some(Box::new(context.op_sel));
                Err(error)
            }
        }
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
    selection: &mut OperationSelection,
    controller: &Controller,
    rename: impl AsyncFn(&Path, &Path) -> io::Result<()>,
) -> Result<(u64, Vec<(PathBuf, PathBuf)>), OperationError> {
    let total = pairs.len() as u64;
    let mut renamed = 0;
    let mut pending = Vec::new();
    let mut pairs = pairs.into_iter();
    while let Some((from, to)) = pairs.next() {
        controller
            .check()
            .await
            .map_err(|state| OperationError::from_state(state, controller))?;
        if from == to {
            selection.left_out += 1;
            continue;
        }
        // Wait for the previous rename before checking this name, which can lead to what that
        // one put in place, as on a drive that ignores case.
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
                selection.changed.extend([from.clone(), to.clone()]);
                selection.moved.push((from.clone(), to.clone()));
                selection.moved_in_place = true;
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
                selection.changed.extend([from.clone(), to.clone()]);
                return Err(destination::unconfirmed(
                    &to,
                    &err.to_string(),
                    Some(&from),
                    destinations.last_completed(),
                    controller,
                ));
            }
            // A folder can get this answer only for a place inside itself. Moving its contents one by
            // one would take the folder apart, so it stays, and the other items go on.
            Err(err)
                if err.kind() == io::ErrorKind::InvalidInput
                    && fs::symlink_metadata(&from).is_ok_and(|item| item.is_dir()) =>
            {
                log::error!(
                    "failed to rename {} to {}: {err}",
                    from.display(),
                    to.display()
                );
                destinations.refused.get_or_insert_with(|| {
                    fl!(
                        "step-rename",
                        name = file_name(&from),
                        cause = recursive::io_text(&err)
                    )
                });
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

/// Size of every one of `items` that is a file, and zero for the others. Empty when the size of
/// any file cannot be read, as then no total is known.
fn file_sizes(
    items: &[ArchiveItem],
    controller: &Controller,
) -> Result<Option<Vec<u64>>, OperationError> {
    let mut sizes = Vec::with_capacity(items.len());
    for item in items {
        checkpoint(controller)?;
        let Ok(meta) = fs::metadata(&item.path) else {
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
        verifying: None,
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
    use std::os::unix::ffi::OsStrExt;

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
    let compound = COMPOUND_EXTENSIONS.iter().find_map(|ext| {
        let stem = file_name.as_bytes().strip_suffix(ext.as_bytes())?;
        Some((OsStr::from_bytes(stem), &ext[1..]))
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

/// Adds `item` to the TAR `archive` as `name`, whatever bytes that is made of.
fn append_item<W: io::Write>(
    archive: &mut tar::Builder<W>,
    item: &ArchiveItem,
    name: &Path,
) -> io::Result<()> {
    let bytes = name.as_os_str().as_encoded_bytes();
    let mut header = tar::Header::new_gnu();
    if name.to_str().is_some() || bytes.len() <= header.as_old().name.len() {
        return append_entry(archive, item, name);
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
    append_entry(archive, item, Path::new("long-name"))
}

/// Adds `item` to the TAR `archive` under the entry name `name`. A named pipe is written here
/// because `tar` names its entry after `path`, which it then refuses as absolute.
fn append_entry<W: io::Write>(
    archive: &mut tar::Builder<W>,
    item: &ArchiveItem,
    name: &Path,
) -> io::Result<()> {
    use std::os::unix::fs::FileTypeExt;

    let path = &item.path;
    if let Some(target) = &item.link {
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&fs::symlink_metadata(path)?, tar::HeaderMode::Complete);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        return archive.append_link(&mut header, name, target);
    }
    let stat = fs::metadata(path)?;
    if stat.file_type().is_fifo() {
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&stat, tar::HeaderMode::Complete);
        header.set_entry_type(tar::EntryType::Fifo);
        header.set_size(0);
        return archive.append_data(&mut header, name, io::empty());
    }
    if stat.is_file() {
        return tar_file::append(archive, &fs::File::open(path)?, name);
    }
    archive.append_path_with_name(path, name)
}

/// Adds each of `items`, named relative to `base`, to the TAR `archive`.
fn append_items<W: io::Write>(
    archive: &mut tar::Builder<W>,
    items: &[ArchiveItem],
    base: &Path,
    controller: &Controller,
    failed: &dyn Fn(&dyn Display) -> OperationError,
) -> Result<(), OperationError> {
    let total_paths = items.len();
    let sizes = file_sizes(items, controller)?;
    let mut bytes_done = 0u64;
    let total_bytes = sizes.as_ref().map(|sizes| sizes.iter().sum());
    for (i, item) in items.iter().enumerate() {
        checkpoint(controller)?;

        let path = &item.path;
        controller.set_progress((i as f32) / total_paths as f32);
        report_archive_progress(controller, i, total_paths, bytes_done, total_bytes, path);

        let relative_path = path
            .strip_prefix(base)
            .map_err(|e| OperationError::from_err(e, controller))?;
        append_item(archive, item, relative_path).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                failed(&archive_items::cut_short(path, base))
            // The system does not say which item its error is about; `tar` does in its own
            } else if e.raw_os_error().is_some() {
                failed(&archive_items::read_failure(path, base, &e))
            } else {
                failed(&e)
            }
        })?;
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

/// How many items a short message names. History names all.
pub(crate) const NAMES_IN_MESSAGE: usize = 3;

/// Lists `names`, or as many of them as `limit` allows and the number of the others.
pub(crate) fn quoted_names(names: &[String], limit: usize) -> String {
    let (named, others) = names.split_at(names.len().min(limit));
    let named: Vec<_> = named.iter().map(|name| format!("\"{name}\"")).collect();
    let named = named.join(", ");
    if others.is_empty() {
        named
    } else {
        fl!("names-and-others", names = named, others = others.len())
    }
}

/// Writes the archive of `items` into `file`, its staging file, and saves it to storage. A failure
/// of that file is reported as one of the destination `to`; the sources are only read.
#[allow(clippy::too_many_arguments)]
fn write_archive(
    file: StagedFile,
    to: &Path,
    items: &[ArchiveItem],
    base: &Path,
    archive_type: ArchiveType,
    level: CompressionLevel,
    threads: CompressionThreads,
    password: &Option<Password>,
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
            append_items(&mut archive, items, base, controller, &failed)?;
            let file = finish_tgz(archive).map_err(|e| failed(&e))?;
            file.get_ref()
                .sync()
                .map_err(|e| Stage::Save.error(to, &e, controller))?;
        }
        ArchiveType::TarZst => {
            let mut archive =
                tar_zst_builder(output, threads, controller.clone()).map_err(|e| failed(&e))?;
            append_items(&mut archive, items, base, controller, &failed)?;
            let file = finish_tar_zst(archive).map_err(|e| failed(&e))?;
            file.get_ref()
                .sync()
                .map_err(|e| Stage::Save.error(to, &e, controller))?;
        }
        ArchiveType::Zip => {
            // Refuse the first item a ZIP cannot hold before compressing anything: opening a
            // named pipe to read it waits for a writer that never comes.
            use std::os::unix::fs::FileTypeExt;
            let as_text = |name: &Path| match name.to_str() {
                Some(text) => Ok(text.to_string()),
                None => {
                    let name = name.to_string_lossy();
                    let message = fl!("archive-zip-name", name = name.as_ref());
                    Err(OperationError::from_err(message, controller))
                }
            };
            let names = items
                .iter()
                .map(|item| {
                    let path = &item.path;
                    let name = path
                        .strip_prefix(base)
                        .map_err(|e| OperationError::from_err(e, controller))?;
                    let text = as_text(name)?;
                    checkpoint(controller)?;
                    // A link is judged by what it leads to, as it is read through. What cannot
                    // be examined is left to the open below.
                    if let Ok(meta) = fs::metadata(path)
                        && meta.file_type().is_fifo()
                    {
                        let message = fl!("archive-zip-pipe", name = text.as_str());
                        return Err(OperationError::from_err(message, controller));
                    }
                    Ok(text)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut archive = zip::ZipWriter::new(io::BufWriter::new(output));

            let total_paths = items.len();
            let sizes = file_sizes(items, controller)?;
            let mut bytes_done = 0u64;
            let total_bytes = sizes.as_ref().map(|sizes| sizes.iter().sum());
            let mut buffer = vec![0; ARCHIVE_CHUNK];
            for (i, (item, relative_path)) in items.iter().zip(names).enumerate() {
                checkpoint(controller)?;

                let path = &item.path;
                controller.set_progress((i as f32) / total_paths as f32);
                report_archive_progress(controller, i, total_paths, bytes_done, total_bytes, path);

                let mut zip_options = zip::write::SimpleFileOptions::default();
                if let Some(Password(password)) = password {
                    zip_options = zip_options.with_aes_encryption(Aes256, password);
                }
                if let Some(target) = &item.link {
                    if let Ok(modified) = fs::symlink_metadata(path).and_then(|m| m.modified())
                        && let Some(last_modified) = archive::system_time_to_zip_date_time(modified)
                    {
                        zip_options = zip_options.last_modified_time(last_modified);
                    }
                    archive
                        .add_symlink(relative_path, as_text(target)?, zip_options)
                        .map_err(|e| failed(&e))?;
                    continue;
                }
                let unreadable = |e: io::Error| {
                    let message = archive_items::read_failure(path, base, &e);
                    OperationError::from_err(message, controller)
                };
                let mut file = fs::File::open(path).map_err(unreadable)?;
                let metadata = file.metadata().map_err(unreadable)?;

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

                        let count = file.read(&mut buffer).map_err(unreadable)?;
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

fn trash_item_label(items: &[TrashItem], missing: &[PathBuf]) -> String {
    let name = match (items.first(), missing.first()) {
        (Some(item), _) => item.name.to_string_lossy().into_owned(),
        (None, Some(path)) => file_name(path).into_owned(),
        (None, None) => return fl!("unknown-folder"),
    };
    label_with_others(&name, items.len() + missing.len())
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

/// Add to `text`, which tells what a move did, that the items the user skipped were kept.
fn with_skipped(text: String, skipped: Option<usize>) -> String {
    if skipped.is_some() {
        fl!("completed-with-skipped", completed = text)
    } else {
        text
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct OperationSelection {
    // Paths to ignore if they are already selected
    pub ignored: Vec<PathBuf>,
    // Paths to select
    pub selected: Vec<PathBuf>,
    /// Copied files that were read back with the same content as their source. This and the next
    /// two are set when a copy or move has finished.
    pub verified: u64,
    /// Files and links that were not copied or moved: skipped by the user, already in place, or
    /// replaced by a later item of the same operation.
    pub left_out: u64,
    /// Whether a move renamed or hard-linked something, which copies nothing that could be
    /// compared.
    pub moved_in_place: bool,
    /// Top-level source and destination paths actually changed by a copy or move.
    pub changed: Vec<PathBuf>,
    /// Confirmed moves of selected roots, including their actual destination names.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Set if the user skipped something in an item whose originals the move removes, so that
    /// it stays in the source: the number of selected items of which nothing was moved because
    /// of it.
    pub skipped: Option<usize>,
    /// Selected items, and items below them, that an archive does not hold because they cannot be
    /// stored in one.
    pub not_archived: Vec<PathBuf>,
    /// Where items of an archive would be that could not be restored: devices, and pipes that the
    /// drive cannot hold.
    pub not_restored: Vec<PathBuf>,
    /// When a move to Trash began, so that undoing it can tell its entries from older ones.
    pub trashed_since: Option<SystemTime>,
}

impl OperationSelection {
    /// Names at most `limit` of the items that an extraction into `to` could not restore.
    pub fn not_restored_text(&self, to: &Path, limit: usize) -> Option<String> {
        (!self.not_restored.is_empty()).then(|| {
            let names = archive_items::name_list(&self.not_restored, to, limit);
            fl!("not-restored", names = names)
        })
    }

    /// `error`, which stopped an extraction into `to`, with what the finished part left out.
    fn with_not_restored(&self, error: OperationError, to: &Path) -> OperationError {
        match self.not_restored_text(to, usize::MAX) {
            Some(text) => with_note(error, Note(text)),
            None => error,
        }
    }
}

/// In-memory progress of an extraction batch waiting for a password.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct ExtractionProgress {
    /// Index of the next archive in the original selection.
    pub next_archive: usize,
    /// Source and output paths of the archives already published.
    pub selection: OperationSelection,
}

/// The password of an archive, which debug output does not reveal.
#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct Password(pub String);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("*")
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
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
        password: Option<Password>,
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
        password: Option<Password>,
        progress: ExtractionProgress,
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
        /// Paths that were to be restored and have no entry in Trash.
        missing: Vec<PathBuf>,
    },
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
        password: Option<Password>,
    },
}

#[derive(Clone, Debug)]
pub enum OperationErrorType {
    Generic(String),
    PasswordRequired,
    /// The unfinished extraction batch and its published outputs.
    ExtractPasswordRequired(Box<ExtractionProgress>),
    /// A failure or cancellation that could not remove its temporary data, or whose finished part
    /// left something out. The note names that, so it is shown even after a cancellation.
    LeftBehind {
        cause: String,
        note: String,
    },
    /// An archive test read the archive and found it damaged. Any other error leaves the test
    /// incomplete.
    Damaged(String),
    /// An operation whose destination outcome is uncertain. The message asks what to check
    /// before retrying, so it is shown even after a cancellation.
    Unconfirmed(String),
}
#[derive(Clone, Debug)]
pub struct OperationError {
    pub kind: OperationErrorType,
    /// Results accumulated before the operation stopped.
    pub selection: Option<Box<OperationSelection>>,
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
            selection: None,
        }
    }

    pub fn from_err<T: ToString>(err: T, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);

        Self {
            kind: OperationErrorType::Generic(err.to_string()),
            selection: None,
        }
    }

    pub fn from_kind(kind: OperationErrorType, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);
        Self {
            kind,
            selection: None,
        }
    }

    pub fn from_msg(m: impl Into<String>) -> Self {
        Self {
            kind: OperationErrorType::Generic(m.into()),
            selection: None,
        }
    }
}

impl std::error::Error for OperationError {}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            OperationErrorType::Generic(s)
            | OperationErrorType::Damaged(s)
            | OperationErrorType::Unconfirmed(s) => s.fmt(f),
            OperationErrorType::LeftBehind { cause, note } => {
                if cause.is_empty() {
                    note.fmt(f)
                } else {
                    write!(f, "{cause}\n{note}")
                }
            }
            OperationErrorType::PasswordRequired
            | OperationErrorType::ExtractPasswordRequired(_) => f.write_str("Password required"),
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
        let text = match self {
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
            Self::Extract { paths, to, .. } => fl!(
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
            Self::Restore { items, .. } => {
                fl!("restoring", items = items.len(), progress = progress())
            }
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
        };
        // These descriptions do not carry a progress argument.
        if status == ControllerStatus::Failed
            && matches!(
                self,
                Self::NewFile { .. }
                    | Self::NewFolder { .. }
                    | Self::NewFromTemplate { .. }
                    | Self::PermanentlyDelete { .. }
                    | Self::Rename { .. }
                    | Self::RemoveFromRecents { .. }
                    | Self::SetExecutableAndLaunch { .. }
                    | Self::SetPermissions { .. }
            )
        {
            format!("{text} ({})", progress())
        } else {
            text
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

    /// The items involved in a job, without their parent paths.
    fn attempted_item_label(&self) -> String {
        match self {
            Self::Compress { paths, .. }
            | Self::Copy { paths, .. }
            | Self::Delete { paths }
            | Self::Move { paths, .. } => item_label(paths),
            Self::Extract { paths, .. }
            | Self::PermanentlyDelete { paths }
            | Self::RemoveFromRecents { paths } => item_label(paths),
            Self::DeleteTrash { items } => trash_item_label(items, &[]),
            Self::Restore { items, missing } => trash_item_label(items, missing),
            Self::EmptyTrash => String::new(),
            Self::NewFile { path }
            | Self::NewFolder { path }
            | Self::SetExecutableAndLaunch { path }
            | Self::SetPermissions { path, .. }
            | Self::Verify { path, .. } => label_with_others(&file_name(path), 1),
            Self::Rename { from, .. } => label_with_others(&file_name(from), 1),
            Self::NewFromTemplate { template, .. } => label_with_others(&file_name(template), 1),
        }
    }

    /// Short, translated description of a failed operation: what was attempted
    /// and on which item, without paths or option values.
    pub fn failed_text(&self) -> String {
        let name = self.attempted_item_label();
        match self {
            Self::Compress { .. } => fl!("failed-compress", name = name),
            Self::Copy { .. } => fl!("failed-copy", name = name),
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

    /// The attempted action and item for the Cancelled section.
    pub fn cancelled_text(&self) -> String {
        let name = self.attempted_item_label();
        match self {
            Self::Compress { .. } => fl!("cancelled-compress", name = name),
            Self::Copy { .. } => fl!("cancelled-copy", name = name),
            Self::Delete { .. } => fl!("cancelled-trash", name = name),
            Self::DeleteTrash { .. } | Self::PermanentlyDelete { .. } => {
                fl!("cancelled-delete", name = name)
            }
            Self::EmptyTrash => fl!("cancelled-empty-trash"),
            Self::Extract { .. } => fl!("cancelled-extract", name = name),
            Self::Move { .. } => fl!("cancelled-move", name = name),
            Self::NewFile { .. } | Self::NewFolder { .. } | Self::NewFromTemplate { .. } => {
                fl!("cancelled-create", name = name)
            }
            Self::RemoveFromRecents { .. } => fl!("cancelled-remove-from-recents", name = name),
            Self::Rename { .. } => fl!("cancelled-rename", name = name),
            Self::Restore { .. } => fl!("cancelled-restore", name = name),
            Self::SetExecutableAndLaunch { .. } => fl!("cancelled-launch", name = name),
            Self::SetPermissions { .. } => fl!("cancelled-set-permissions", name = name),
            Self::Verify { .. } => fl!("cancelled-verify", name = name),
        }
    }

    /// Dialog text for a failure: the action and item, then the cause.
    pub fn failed_message(&self, cause: &str) -> String {
        format!("{}\n{cause}", self.failed_text())
    }

    /// What was done, without a claim of verification, which [`Self::verified_text`] makes.
    /// `done` is what the operation returned.
    pub fn completed_text(&self, done: &OperationSelection) -> String {
        self.completed_text_naming(done, usize::MAX)
    }

    /// [`Self::completed_text`], naming at most `limit` of the items left out of an archive or not
    /// restored from one.
    fn completed_text_naming(&self, done: &OperationSelection, limit: usize) -> String {
        let moved = |paths: &[PathBuf]| paths.len() - done.skipped.unwrap_or(0);
        let text = match self {
            Self::Compress { paths, to, .. } => {
                let archived = |path: &&PathBuf| !done.not_archived.contains(path);
                let text = fl!(
                    "compressed",
                    items = paths.iter().filter(archived).count(),
                    from = paths_parent_name(paths),
                    to = file_name(to)
                );
                if done.not_archived.is_empty() {
                    text
                } else {
                    let base = archive_base(paths);
                    fl!(
                        "compressed-without-special",
                        completed = text,
                        names = archive_items::name_list(&done.not_archived, &base, limit)
                    )
                }
            }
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
            Self::Extract { paths, to, .. } => {
                let text = fl!(
                    "extracted",
                    items = paths.len(),
                    from = paths_parent_name(paths),
                    to = file_name(to)
                );
                match done.not_restored_text(to, limit) {
                    Some(note) => fl!("extracted-with-note", completed = text, note = note),
                    None => text,
                }
            }
            Self::Move { paths, to, .. } => fl!(
                "moved",
                items = moved(paths),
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
            Self::Restore { items, .. } => fl!("restored", items = items.len()),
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
        };
        with_skipped(text, done.skipped)
    }

    /// What a copy or move with verification did, if there is something to tell about the
    /// comparison. A move that renamed or linked all it moved has compared nothing.
    pub fn verified_text(&self, done: &OperationSelection) -> Option<String> {
        let (paths, to, moving) = match self {
            Self::Copy {
                paths,
                to,
                verify: true,
            } => (paths, to, false),
            Self::Move {
                paths,
                to,
                verify: true,
                ..
            } => (paths, to, true),
            _ => return None,
        };
        let (items, from, to) = (paths.len(), paths_parent_name(paths), file_name(to));
        let (verified, left) = (done.verified, done.left_out);
        let text = match (verified, left, done.moved_in_place) {
            (0, 0, _) | (0, _, true) => return None,
            (_, 0, true) => fl!(
                "moved-partly-verified",
                items = items,
                from = from,
                to = to,
                verified = verified
            ),
            (_, 0, false) if moving => fl!("moved-verified", items = items, from = from, to = to),
            (_, 0, false) => fl!("copied-verified", items = items, from = from, to = to),
            _ if moving => fl!(
                "moved-verified-left-out",
                from = from,
                to = to,
                verified = verified,
                left = left
            ),
            _ => fl!(
                "copied-verified-left-out",
                from = from,
                to = to,
                verified = verified,
                left = left
            ),
        };
        Some(with_skipped(text, done.skipped))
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
            | Self::Verify { .. } => true,
            Self::NewFile { .. }
            | Self::NewFolder { .. }
            | Self::NewFromTemplate { .. }
            | Self::RemoveFromRecents { .. }
            | Self::Rename { .. }
            | Self::SetExecutableAndLaunch { .. }
            | Self::SetPermissions { .. } => false,
        }
    }

    pub fn toast(&self, done: &OperationSelection) -> Option<String> {
        match self {
            Self::Compress { .. } | Self::Delete { .. } | Self::Extract { .. } => {
                Some(self.completed_text_naming(done, NAMES_IN_MESSAGE))
            }
            // The folder shown afterwards does not tell that something stayed in the other one
            Self::Move { .. } if done.skipped.is_some() => {
                Some(self.completed_text_naming(done, NAMES_IN_MESSAGE))
            }
            //TODO: more toasts
            _ => None,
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

                        let Collected { items, left_out } =
                            archive_items::collect(paths, &base, &controller)?;
                        let not_archived: Vec<_> = left_out.into_iter().collect();
                        if items.is_empty() {
                            let names =
                                archive_items::name_list(&not_archived, &base, NAMES_IN_MESSAGE);
                            return Err(OperationError::from_err(
                                fl!("archive-only-special", names = names),
                                &controller,
                            ));
                        }

                        // A selected folder and an item inside it, or one item listed twice
                        if let Some(name) = archive_items::duplicate_entry(&items, &base) {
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
                                    &items,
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
                            not_archived,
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
            Self::Delete { paths } => {
                let since = SystemTime::now();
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
                Ok(OperationSelection {
                    trashed_since: Some(since),
                    ..OperationSelection::default()
                })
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
                progress,
            } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let op_sel = compio::runtime::spawn_blocking(move || {
                        let controller = controller_clone;
                        let password = password.map(|Password(text)| text);
                        let total_paths = paths.len();
                        let ExtractionProgress {
                            next_archive,
                            selection: mut op_sel,
                        } = progress;
                        for (i, path) in paths.iter().enumerate().skip(next_archive) {
                            futures::executor::block_on(async {
                                controller
                                    .check()
                                    .await
                                    .map_err(|s| OperationError::from_state(s, &controller))
                            })
                            .map_err(|error| op_sel.with_not_restored(error, &to))?;

                            controller.set_progress((i as f32) / total_paths as f32);
                            // Counts of what is inside the archive are reported once it is
                            // opened, if it tells them.
                            controller.set_snapshot(ProgressSnapshot {
                                current_path: Some(path.clone()),
                                ..ProgressSnapshot::default()
                            });

                            if let Some(file_name) = path.file_name() {
                                // Each archive appears as soon as it is complete
                                let mut not_restored = Vec::new();
                                let new_dir = extraction::into_new_folder(
                                    &to,
                                    get_directory_name(file_name),
                                    &controller,
                                    |dir| {
                                        not_restored = archive::extract(
                                            path,
                                            dir,
                                            &to,
                                            &password,
                                            &controller,
                                        )?;
                                        Ok(())
                                    },
                                );
                                let new_dir = match new_dir {
                                    Ok(dir) => dir,
                                    Err(mut error) => {
                                        if matches!(
                                            error.kind,
                                            OperationErrorType::PasswordRequired
                                        ) {
                                            error.kind =
                                                OperationErrorType::ExtractPasswordRequired(
                                                    Box::new(ExtractionProgress {
                                                        next_archive: i,
                                                        selection: op_sel,
                                                    }),
                                                );
                                            return Err(error);
                                        }
                                        return Err(op_sel.with_not_restored(error, &to));
                                    }
                                };

                                op_sel.ignored.push(path.clone());
                                op_sel
                                    .not_restored
                                    .extend(not_restored.iter().map(|item| new_dir.join(item)));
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
            Self::Restore { items, missing } => {
                let total = items.len();
                let mut paths = Vec::with_capacity(total);
                let mut failures: Vec<String> = missing
                    .iter()
                    .map(|path| fl!("restore-not-in-trash", name = file_name(path)))
                    .collect();
                for (i, item) in items.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((i as f32) / (total as f32));
                    controller.set_files(i as u64, total as u64, Some(item.original_path.clone()));

                    let path = item.original_path.clone();

                    match compio::runtime::spawn_blocking(|| Trash::restore(item))
                        .await
                        .map_err(wrap_compio_spawn_error)?
                    {
                        Ok(()) => paths.push(path),
                        // One file that cannot come back must not keep the others in Trash
                        Err(reason) => failures.push(fl!(
                            "restore-failed",
                            name = file_name(&path),
                            reason = reason
                        )),
                    }
                }
                let selection = OperationSelection {
                    selected: paths,
                    ..OperationSelection::default()
                };
                if failures.is_empty() {
                    Ok(selection)
                } else {
                    let mut error = OperationError::from_err(failures.join("\n"), &controller);
                    error.selection = Some(Box::new(selection));
                    Err(error)
                }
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
                    archive::verify(&path, &password.map(|Password(text)| text), &controller)?;
                    // Nothing was changed, so the view and its selection stay as they are
                    Ok(OperationSelection::default())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
            }
        };

        if paths.is_ok() {
            controller_clone.set_progress(1.0);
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
mod tests;
