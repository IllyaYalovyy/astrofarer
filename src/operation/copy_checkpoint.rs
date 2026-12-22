// SPDX-License-Identifier: GPL-3.0-only

//! The saved record of how far the copy of a regular file got, so that it can be continued.
//!
//! The data goes into a private partial file beside the destination, while an empty file holds
//! the destination's name, so that nothing else takes it for free. The record, kept in a local
//! folder, names the source, the destination and the partial file and how many bytes of it are
//! confirmed. A copy that ends removes both, unless storage was disconnected under it, so a record
//! whose copy is not running was interrupted: [`interrupted`] lists those.
//!
//! A record never claims more than the partial file holds: the data is saved to storage before
//! the record that counts it, and the record is replaced in one step. The record alone is not
//! trusted: [`Checkpoint::resume`] checks both files again and compares the confirmed bytes with
//! the source. A process stopped while saving leaves the previous record. One stopped inside
//! [`Checkpoint::create`] can leave empty files behind.
//!
//! Whoever writes a partial file holds a lock on it, so that no one else continues or discards a
//! copy that is running, in this process or another.
//!
//! A copy of several files has a [record of its own](super::tree_checkpoint), which includes the
//! records of the large files among them.

use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::{self, Write};
use std::ops::Deref;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::checkpoint_lock::LockedFile;
use super::{
    Controller, OperationError, checkpoint as wait_or_stop, tree_checkpoint, verify as comparison,
};
use crate::fl;

/// First field of a record. The number changes with the fields.
const HEADER: &str = "astrofarer-copy-checkpoint 3";

/// Bytes read at a time.
const CHUNK: usize = 128 * 1024;

/// Bytes copied between two records of how far the copy got. Smaller files are copied without
/// a checkpoint.
#[cfg(not(test))]
pub(crate) const CONFIRM_EVERY: u64 = 64 * 1024 * 1024;
/// Tests record often, to stop little copies after a record.
#[cfg(test)]
pub(crate) const CONFIRM_EVERY: u64 = 2 * CHUNK as u64;

/// Where the records of copies to `destination` are kept.
#[cfg(not(test))]
pub(crate) fn store_for(_destination: &Path) -> Option<PathBuf> {
    store()
}

/// The folder of the records.
#[cfg(not(test))]
pub(crate) fn store() -> Option<PathBuf> {
    dirs::state_dir().map(|dir| dir.join("astrofarer").join("interrupted-copies"))
}

/// Tests keep no records, so that none reaches the user's, except for the destinations they
/// [register](test_store::Recording).
#[cfg(test)]
pub(crate) fn store_for(destination: &Path) -> Option<PathBuf> {
    test_store::find(destination)
}

#[cfg(test)]
pub(crate) fn store() -> Option<PathBuf> {
    None
}

#[cfg(test)]
pub(crate) mod test_store {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    static STORES: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());

    /// Keeps the records of copies into a folder in `store`, until dropped.
    pub(crate) struct Recording(PathBuf);

    impl Recording {
        pub(crate) fn new(folder: &Path, store: &Path) -> Self {
            stores().push((folder.to_path_buf(), store.to_path_buf()));
            Self(folder.to_path_buf())
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            stores().retain(|(folder, _)| *folder != self.0);
        }
    }

    fn stores() -> std::sync::MutexGuard<'static, Vec<(PathBuf, PathBuf)>> {
        STORES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn find(destination: &Path) -> Option<PathBuf> {
        stores()
            .iter()
            .find(|(folder, _)| destination.starts_with(folder))
            .map(|(_, store)| store.clone())
    }
}

/// A copy that was recorded and is not running, as it is offered to the user.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct InterruptedCopy {
    pub record: PathBuf,
    pub source: PathBuf,
    pub destination: PathBuf,
    /// Confirmed bytes
    pub copied: u64,
    /// Size of the source when it was being copied
    pub size: u64,
    /// Whether the copy was to be compared with its source
    pub verify: bool,
    /// Set for a copy of several files. `source` and `destination` are then those of its first
    /// item, and `copied` and `size` are zero.
    pub tree: Option<InterruptedTree>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct InterruptedTree {
    /// Where each item of the job was being copied to
    pub destinations: Vec<PathBuf>,
    /// Files recorded as copied
    pub files: usize,
}

impl InterruptedCopy {
    /// Items that the job was copying.
    pub fn items(&self) -> usize {
        self.tree.as_ref().map_or(1, |tree| tree.destinations.len())
    }
}

/// The copies recorded in `store` that nothing is writing. Records that cannot be read are left
/// where they are. A file copied as part of a job is listed with that job only.
pub(crate) fn interrupted(store: &Path) -> Vec<InterruptedCopy> {
    let trees = tree_checkpoint::all(store);
    let mut copies: Vec<_> = saved(store)
        .into_iter()
        .filter(|checkpoint| {
            !trees.iter().any(|tree| {
                tree.journal
                    .claims(checkpoint.source(), checkpoint.destination())
            })
        })
        // Anything else wrong is for resuming to tell
        .filter(|checkpoint| {
            !checkpoint
                .probe_lock()
                .is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock)
                // A copy may finish and remove its record while we wait for the lock.
                && checkpoint.record.try_exists().unwrap_or(true)
        })
        .map(|checkpoint| InterruptedCopy {
            record: checkpoint.record,
            source: checkpoint.source,
            destination: checkpoint.destination,
            copied: checkpoint.confirmed,
            size: checkpoint.source_identity.len,
            verify: checkpoint.verify,
            tree: None,
        })
        .collect();
    copies.extend(
        trees
            .into_iter()
            .filter(|tree| !tree.running)
            .filter_map(|found| {
                let (source, destination) = found.journal.items.first()?.clone();
                let destinations = found.journal.items.iter().map(|(_, to)| to.clone());
                Some(InterruptedCopy {
                    record: found.path,
                    source,
                    destination,
                    copied: 0,
                    size: 0,
                    verify: found.journal.verify,
                    tree: Some(InterruptedTree {
                        destinations: destinations.collect(),
                        files: found.journal.copied(),
                    }),
                })
            }),
    );
    copies.sort_by(|a, b| (&a.destination, &a.record).cmp(&(&b.destination, &b.record)));
    copies
}

/// The records of single files in `store`, running or not.
pub(super) fn saved(store: &Path) -> Vec<Checkpoint> {
    let entries = match fs::read_dir(store) {
        Ok(entries) => entries,
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                log::warn!("failed to read {}: {err}", store.display());
            }
            return Vec::new();
        }
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension() != Some(OsStr::new("checkpoint")) {
                return None;
            }
            Checkpoint::load(&path)
                .inspect_err(|err| log::warn!("failed to load {}: {err}", path.display()))
                .ok()
        })
        .collect()
}

/// Continues an interrupted copy of one file to its end, comparing it with its source if that
/// was asked for. `on_progress` is told how many bytes are in place. Whatever fails keeps the
/// checkpoint.
pub(super) async fn continue_copy(
    mut checkpoint: Checkpoint,
    controller: &Controller,
    mut on_progress: impl FnMut(u64) + Send + 'static,
) -> io::Result<()> {
    let stopped = || io::Error::other("continuing the copy stopped");
    let filling = controller.clone();
    let (checkpoint, filled) = compio::runtime::spawn_blocking(move || {
        on_progress(checkpoint.confirmed());
        let filled = checkpoint.fill(&filling, on_progress)?;
        io::Result::Ok((checkpoint, filled))
    })
    .await
    .map_err(|_| stopped())??;

    // A copy found in place was compared as a whole already
    if checkpoint.verify() && !filled.published {
        let same = comparison::same_content(checkpoint.source(), checkpoint.partial(), controller)
            .await
            .map_err(|interrupted| match interrupted {
                comparison::Interrupted::Source(err) | comparison::Interrupted::Copy(err) => err,
                comparison::Interrupted::Stopped(state) => {
                    io::Error::other(OperationError::from_state(state, controller))
                }
            })?;
        if !same {
            let path = checkpoint.destination().display().to_string();
            return Err(io::Error::other(fl!("verification-failed", path = path)));
        }
    }

    compio::runtime::spawn_blocking(move || checkpoint.finish(filled))
        .await
        .map_err(|_| stopped())?
}

/// A copy that has all its bytes, to be [finished](Checkpoint::finish).
#[derive(Debug)]
pub(crate) struct Filled {
    /// The partial file, locked
    file: LockedCopy,
    source: Metadata,
    /// Whether it already has the destination's name
    pub(crate) published: bool,
}

/// Keep ownership in the store even if the open data file loses both of its names.
#[derive(Debug)]
pub(crate) struct LockedCopy {
    file: LockedFile,
    _record_lock: LockedFile,
}

impl Deref for LockedCopy {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

/// What tells whether a file is still the one that was recorded: the source that was being copied
/// or the empty file holding the destination's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) len: u64,
    pub(super) modified: i64,
    pub(super) modified_nanos: i64,
}

impl FileIdentity {
    /// Whether this is the file of `other`. The device number is left out: mounting a drive or
    /// share again can change it. Resuming also compares the content already copied.
    pub(super) fn same_file(&self, other: &Self) -> bool {
        (self.inode, self.len, self.modified, self.modified_nanos)
            == (other.inode, other.len, other.modified, other.modified_nanos)
    }

    /// A symlink is not followed, and only a regular file has an identity.
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        Ok(Self::from(&metadata))
    }
}

impl From<&Metadata> for FileIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: metadata.mtime(),
            modified_nanos: metadata.mtime_nsec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Checkpoint {
    record: PathBuf,
    source: PathBuf,
    source_identity: FileIdentity,
    destination: PathBuf,
    /// The empty file holding the destination's name
    placeholder: FileIdentity,
    partial: PathBuf,
    /// Device and inode, so that another file under the same name is not taken for it
    partial_identity: (u64, u64),
    confirmed: u64,
    verify: bool,
}

impl Checkpoint {
    /// Starts the copy of `source` to the new file `destination`: takes that name with an empty
    /// file, creates an empty partial file beside it, readable only by its owner, and a record in
    /// `store` that confirms none of it. The partial file is returned locked, so that nothing
    /// resumes the copy while it is open. Fails if the destination exists.
    ///
    /// The source is identified now, so call this before reading it. `verify` is kept for
    /// whoever continues the copy.
    pub(crate) fn create(
        store: &Path,
        source: &Path,
        destination: &Path,
        verify: bool,
    ) -> io::Result<(Self, LockedCopy)> {
        let destination = std::path::absolute(destination)?;
        let folder = folder_of(&destination)?;
        let source = std::path::absolute(source)?;
        let source_identity = FileIdentity::of(&source)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(store)?;

        // Remove the files again if the record cannot be saved.
        let held = File::create_new(&destination)?;
        let placeholder = tempfile::TempPath::try_from_path(&destination)?;
        let (file, partial) = tempfile::Builder::new()
            .prefix(".astrofarer-")
            .suffix(".part")
            .tempfile_in(folder)?
            .into_parts();
        let file = LockedFile::acquire(file, File::try_lock)?;
        let record = tempfile::Builder::new()
            .suffix(".checkpoint")
            .tempfile_in(std::path::absolute(store)?)?;

        let metadata = file.metadata()?;
        let checkpoint = Self {
            record: record.path().to_path_buf(),
            source,
            source_identity,
            destination,
            placeholder: FileIdentity::from(&held.metadata()?),
            partial: partial.to_path_buf(),
            partial_identity: (metadata.dev(), metadata.ino()),
            confirmed: 0,
            verify,
        };
        let lock_path = tempfile::TempPath::try_from_path(checkpoint.lock_path())?;
        let record_lock = checkpoint.lock_record()?;
        if let Err(err) = checkpoint.save(0) {
            // A failed directory sync may have left the record visible.
            drop(record);
            return Err(err);
        }

        record.into_temp_path().keep()?;
        lock_path.keep()?;
        placeholder.keep()?;
        partial.keep()?;
        Ok((
            checkpoint,
            LockedCopy {
                file,
                _record_lock: record_lock,
            },
        ))
    }

    /// Reads the record at `record`. What it claims is only given out by [`Self::resume`].
    pub(crate) fn load(record: &Path) -> io::Result<Self> {
        let bytes = fs::read(record)?;
        Self::decode(record, &bytes).ok_or_else(|| invalid("damaged copy checkpoint"))
    }

    /// Where the record is, to [`Self::load`] it again.
    #[cfg(test)]
    pub(crate) fn record(&self) -> &Path {
        &self.record
    }

    /// Records other device numbers, as if the drives or shares had been mounted again.
    #[cfg(test)]
    pub(crate) fn remounted(record: &Path) -> io::Result<()> {
        let mut checkpoint = Self::load(record)?;
        checkpoint.source_identity.device += 1;
        checkpoint.placeholder.device += 1;
        checkpoint.partial_identity.0 += 1;
        checkpoint.save(checkpoint.confirmed)
    }

    pub(crate) fn source(&self) -> &Path {
        &self.source
    }

    pub(crate) fn destination(&self) -> &Path {
        &self.destination
    }

    pub(crate) fn partial(&self) -> &Path {
        &self.partial
    }

    pub(crate) fn confirmed(&self) -> u64 {
        self.confirmed
    }

    /// Size of the source when it was being copied.
    pub(crate) fn size(&self) -> u64 {
        self.source_identity.len
    }

    pub(crate) fn verify(&self) -> bool {
        self.verify
    }

    /// Whether the source and the folder of the destination are there to look at.
    pub(crate) fn reachable(&self) -> bool {
        fs::symlink_metadata(&self.source).is_ok()
            && folder_of(&self.destination).is_ok_and(Path::is_dir)
    }

    /// The partial file, open for writing and locked, and how many of its first bytes are those
    /// of the source. Anything after them is to be written again.
    ///
    /// Fails, changing nothing, if the source or the partial file is gone or is not what the
    /// record describes, if the confirmed bytes of the two differ, or if the partial file is
    /// still being written. Blocks while it reads those bytes.
    pub(crate) fn resume(&self, controller: &Controller) -> io::Result<(LockedCopy, u64)> {
        let record_lock = self.lock_record()?;
        let (source, _) = self.open_source()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.partial)
            .map_err(|err| match err.kind() {
                io::ErrorKind::NotFound => restart(io::ErrorKind::NotFound, String::new()),
                _ => err,
            })?;
        let file = LockedFile::acquire(file, File::try_lock)?;
        // Whoever held the lock before may have published the file, which is then not to be
        // written to
        self.check_partial_name()?;
        if fs::symlink_metadata(&self.destination).is_ok_and(|there| self.is_partial(&there)) {
            return Err(invalid("the copy is already in place"));
        }
        // The previous holder may have saved more progress while we waited for the lock.
        let saved = Self::load(&self.record)?;
        let confirmed = saved.confirmed;
        if *self
            != (Self {
                confirmed: self.confirmed,
                ..saved
            })
        {
            return Err(io::Error::other(
                "the copy checkpoint changed while reopening it",
            ));
        }
        self.check_partial(&file, confirmed)?;
        check_same_start(&source, &file, confirmed, controller).map_err(|err| {
            match err.kind() {
                io::ErrorKind::InvalidData => partial_changed(),
                _ => err,
            }
        })?;
        Ok((
            LockedCopy {
                file,
                _record_lock: record_lock,
            },
            confirmed,
        ))
    }

    /// Continues the copy to its end: [fills](Self::fill) and [finishes](Self::finish) it.
    #[cfg(test)]
    pub(crate) fn complete(
        &mut self,
        controller: &Controller,
        on_progress: impl FnMut(u64),
    ) -> io::Result<()> {
        let filled = self.fill(controller, on_progress)?;
        self.finish(filled)
    }

    /// Continues an interrupted copy until its partial file holds the whole source:
    /// [resumes](Self::resume) it and copies the rest. `on_progress` is told how many bytes are
    /// in place. Blocks; the controller can pause or stop it.
    ///
    /// A call that failed or was interrupted can be repeated.
    pub(crate) fn fill(
        &mut self,
        controller: &Controller,
        mut on_progress: impl FnMut(u64),
    ) -> io::Result<Filled> {
        let there = match fs::symlink_metadata(&self.destination) {
            Ok(metadata) => Some(metadata),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        match there {
            // Stopped after publishing, before the record was removed
            Some(metadata) if self.is_partial(&metadata) => {
                let (file, source) = self.check_published(controller)?;
                on_progress(source.len());
                Ok(Filled {
                    file,
                    source,
                    published: true,
                })
            }
            Some(metadata) if !self.is_placeholder(&metadata) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the destination of the copy exists",
            )),
            // The name is free or still held for this copy
            _ => {
                let (file, offset) = self.resume(controller)?;
                self.confirmed = offset;
                let source = self.copy_rest(&file, offset, controller, &mut on_progress)?;
                Ok(Filled {
                    file,
                    source,
                    published: false,
                })
            }
        }
    }

    /// Gives a filled copy the destination's name and removes the record.
    ///
    /// Nothing gets that name if the source changed since or if the name is taken.
    pub(crate) fn finish(&self, filled: Filled) -> io::Result<()> {
        if !filled.published {
            self.check_source()?;
            self.publish()?;
        }
        self.settle(&filled.file, &filled.source)
    }

    /// Gives the published copy the attributes of its source, saves it and removes the record.
    pub(crate) fn settle(&self, file: &File, source: &Metadata) -> io::Result<()> {
        keep_attributes(file, source, &self.destination);
        file.sync_all()?;
        File::open(folder_of(&self.destination)?)?.sync_all()?;
        remove_if(&self.partial, |there| self.is_partial(there))?;
        self.remove_record()
    }

    /// Copies what follows the first `offset` bytes of the source into `file`, the resumed
    /// partial file. Returns what the source was like.
    fn copy_rest(
        &mut self,
        file: &File,
        mut offset: u64,
        controller: &Controller,
        on_progress: &mut impl FnMut(u64),
    ) -> io::Result<Metadata> {
        let (source, metadata) = self.open_source()?;
        // What was written but never confirmed goes
        file.set_len(offset)?;
        on_progress(offset);

        let mut buf = vec![0; CHUNK];
        while offset < metadata.len() {
            wait_or_stop(controller).map_err(io::Error::other)?;
            let count = (metadata.len() - offset).min(CHUNK as u64) as usize;
            source.read_exact_at(&mut buf[..count], offset)?;
            #[cfg(test)]
            super::destination::reach(super::destination::Stage::Write, &self.partial)?;
            file.write_all_at(&buf[..count], offset)?;
            offset += count as u64;
            on_progress(offset);
            if offset - self.confirmed >= CONFIRM_EVERY {
                self.confirm(file, offset)?;
            }
        }
        self.confirm(file, offset)?;

        wait_or_stop(controller).map_err(io::Error::other)?;
        // A source written to or replaced meanwhile may have been copied only in part
        self.check_source()?;
        Ok(metadata)
    }

    /// Gives the partial file the destination's name, which has to be free or still held for
    /// this copy. Fails with `AlreadyExists`, leaving what has the name as it is, if another
    /// file has it, or the empty one holding it was written to or touched.
    pub(crate) fn publish(&self) -> io::Result<()> {
        // The name is moved, so it has to still be that of the file that was written
        self.check_partial_name()?;
        // Swapped, so that what held the name can be looked at without anything replacing it
        match super::destination::exchange(&self.partial, &self.destination) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return super::destination::publish_noclobber(&self.partial, &self.destination);
            }
            Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                let there = fs::symlink_metadata(&self.destination);
                if there.is_ok_and(|there| self.is_placeholder(&there)) {
                    return fs::rename(&self.partial, &self.destination);
                }
                return super::destination::publish_noclobber(&self.partial, &self.destination);
            }
            Err(err) => return Err(err),
        }
        // Only this copy uses the name of its partial file
        if fs::symlink_metadata(&self.partial).is_ok_and(|there| self.is_placeholder(&there)) {
            if let Err(err) = fs::remove_file(&self.partial) {
                log::warn!("failed to remove {}: {err}", self.partial.display());
            }
            return Ok(());
        }
        super::destination::exchange(&self.partial, &self.destination)?;
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the destination of the copy exists",
        ))
    }

    /// The file under the destination's name and what the source is like, if that file is still
    /// the finished partial one with the content of the source.
    fn check_published(&self, controller: &Controller) -> io::Result<(LockedCopy, Metadata)> {
        let record_lock = self.lock_record()?;
        let (source, metadata) = self.open_source()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.destination)?;
        let file = LockedFile::acquire(file, File::try_lock)?;
        // The previous holder may have finished publishing and removed this checkpoint.
        fs::symlink_metadata(&self.record)?;
        self.check_partial(&file, metadata.len())?;
        if file.metadata()?.len() != metadata.len() {
            return Err(partial_changed());
        }
        check_same_start(&source, &file, metadata.len(), controller)?;
        Ok((
            LockedCopy {
                file,
                _record_lock: record_lock,
            },
            metadata,
        ))
    }

    fn check_source(&self) -> io::Result<()> {
        if !FileIdentity::of(&self.source)?.same_file(&self.source_identity) {
            return Err(source_changed());
        }
        Ok(())
    }

    /// The source, open for reading, if it is still the one that was being copied.
    fn open_source(&self) -> io::Result<(File, Metadata)> {
        // Looked at before opening, which would wait on a pipe
        self.check_source()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.source)?;
        let metadata = file.metadata()?;
        if !FileIdentity::from(&metadata).same_file(&self.source_identity) {
            return Err(source_changed());
        }
        Ok((file, metadata))
    }

    /// Saves `file`, the partial file, to storage and then records that its first `offset` bytes
    /// are copied. On failure the record confirms either what it did before or `offset`.
    pub(crate) fn confirm(&mut self, file: &File, offset: u64) -> io::Result<()> {
        file.sync_all()?;
        self.record_saved(file, offset)
    }

    /// Records that the first `offset` bytes of `file` are copied. The caller has saved them to
    /// storage.
    pub(crate) fn record_saved(&mut self, file: &File, offset: u64) -> io::Result<()> {
        self.check_partial(file, offset)?;
        self.save(offset)?;
        self.confirmed = offset;
        Ok(())
    }

    /// Removes the partial file, the empty file holding the destination's name and the record. A
    /// file that took the place of either is left alone. The caller holds the record lock.
    /// Can be called again if it fails. Returns where an empty file may be left under the
    /// destination's name, or another file that held it while it was removed.
    pub(crate) fn discard(&self) -> io::Result<Option<PathBuf>> {
        // The partial file goes first; the record and the lock that serializes its users go last
        remove_if(&self.partial, |there| self.is_partial(there))?;
        // That name is public, so it may be another's by the time it is removed
        let left =
            super::destination::remove_own(&self.destination, |there| self.is_placeholder(there))
                .err();
        self.remove_record()?;
        Ok(left)
    }

    fn remove_record(&self) -> io::Result<()> {
        remove_if(&self.record, |_| true)?;
        remove_if(&self.lock_path(), |_| true)
    }

    /// Removes an interrupted copy, unless it is being written. Only what [`Self::discard`]
    /// removes goes. Returns the name of a partial file that may be left, because what is there
    /// cannot be told to be it or its folder cannot be reached.
    pub(crate) fn discard_interrupted(&self) -> io::Result<Option<PathBuf>> {
        let _record_lock = match self.lock_record() {
            Ok(lock) => lock,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let _data_lock = self.lock_data_file(File::try_lock)?;
        let left = match fs::symlink_metadata(&self.partial) {
            Ok(metadata) => !self.is_partial(&metadata),
            Err(err) => {
                err.kind() == io::ErrorKind::NotFound && !folder_of(&self.partial)?.is_dir()
            }
        };
        let placeholder = self.discard()?;
        Ok(left.then(|| self.partial.clone()).or(placeholder))
    }

    fn lock_path(&self) -> PathBuf {
        self.record.with_extension("lock")
    }

    /// The lock file stays at the same inode when saving progress replaces the record.
    fn lock_record(&self) -> io::Result<LockedFile> {
        fs::symlink_metadata(&self.record)?;
        #[cfg(test)]
        tests::before_lock_open();
        let path = self.lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let lock = LockedFile::acquire(file, File::try_lock)?;
        // Discard or publication can remove the record while we wait. An opener racing that
        // removal can also have created a new lock file after the old one was removed.
        if let Err(err) = fs::symlink_metadata(&self.record) {
            if err.kind() == io::ErrorKind::NotFound {
                let opened = lock.metadata()?;
                remove_if(&path, |there| {
                    (there.dev(), there.ino()) == (opened.dev(), opened.ino())
                })?;
            }
            return Err(err);
        }
        Ok(lock)
    }

    fn probe_lock(&self) -> io::Result<()> {
        #[cfg(test)]
        tests::before_lock_open();
        let _record_lock = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.lock_path())
        {
            Ok(file) => Some(LockedFile::acquire(file, File::try_lock_shared)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        self.lock_data_file(File::try_lock_shared).map(drop)
    }

    /// Check the data inode as well for writers that predate the store lock.
    fn lock_data_file(
        &self,
        lock: fn(&File) -> Result<(), fs::TryLockError>,
    ) -> io::Result<Option<LockedFile>> {
        let mut observed = false;
        for path in [&self.partial, &self.destination] {
            // Looked at before opening to avoid unrelated files.
            if fs::symlink_metadata(path).is_ok_and(|there| self.is_partial(&there)) {
                observed = true;
                #[cfg(test)]
                if let Some(callback) = tests::BEFORE_DATA_LOCK_OPEN.take() {
                    callback();
                }
                match OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)
                {
                    Ok(file) if self.is_partial(&file.metadata()?) => {
                        return LockedFile::acquire(file, lock).map(Some);
                    }
                    // Publication can move the locked inode to the destination in this window.
                    Ok(_) => {}
                    Err(err) => match fs::symlink_metadata(path) {
                        Ok(there) if !self.is_partial(&there) => {}
                        Err(missing) if missing.kind() == io::ErrorKind::NotFound => {}
                        _ => return Err(err),
                    },
                }
            }
        }
        // A renamed folder can hide the inode while a legacy writer still holds its flock.
        if observed {
            Err(io::ErrorKind::WouldBlock.into())
        } else {
            Ok(None)
        }
    }

    /// By inode alone, as in [`FileIdentity::same_file`].
    fn is_partial(&self, metadata: &Metadata) -> bool {
        metadata.ino() == self.partial_identity.1
    }

    fn is_placeholder(&self, metadata: &Metadata) -> bool {
        metadata.is_file() && FileIdentity::from(metadata).same_file(&self.placeholder)
    }

    fn check_partial_name(&self) -> io::Result<()> {
        if !self.is_partial(&fs::symlink_metadata(&self.partial)?) {
            return Err(partial_changed());
        }
        Ok(())
    }

    fn check_partial(&self, file: &File, offset: u64) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || !self.is_partial(&metadata) || metadata.len() < offset {
            return Err(partial_changed());
        }
        Ok(())
    }

    /// Replaces the record by one confirming `offset` bytes.
    fn save(&self, offset: u64) -> io::Result<()> {
        let folder = folder_of(&self.record)?;
        let mut staged = tempfile::NamedTempFile::new_in(folder)?;
        staged.write_all(&self.encode(offset))?;
        staged.as_file().sync_all()?;
        staged.persist(&self.record)?;
        File::open(folder)?.sync_all()
    }

    /// Every field ends with a NUL byte, which no path contains, so a cut off record shows.
    fn encode(&self, offset: u64) -> Vec<u8> {
        let identity = |file: &FileIdentity| {
            [
                file.device.to_string(),
                file.inode.to_string(),
                file.len.to_string(),
                file.modified.to_string(),
                file.modified_nanos.to_string(),
            ]
        };
        let numbers = [
            self.partial_identity.0.to_string(),
            self.partial_identity.1.to_string(),
            offset.to_string(),
            u8::from(self.verify).to_string(),
        ];
        let mut bytes = Vec::new();
        for field in [
            HEADER.as_bytes(),
            self.source.as_os_str().as_bytes(),
            self.destination.as_os_str().as_bytes(),
            self.partial.as_os_str().as_bytes(),
        ]
        .into_iter()
        .map(<[u8]>::to_vec)
        .chain(identity(&self.source_identity).map(String::into_bytes))
        .chain(identity(&self.placeholder).map(String::into_bytes))
        .chain(numbers.map(String::into_bytes))
        {
            bytes.extend_from_slice(&field);
            bytes.push(0);
        }
        bytes
    }

    fn decode(record: &Path, bytes: &[u8]) -> Option<Self> {
        fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
            std::str::from_utf8(field).ok()?.parse().ok()
        }
        let path = |field: &[u8]| PathBuf::from(OsStr::from_bytes(field));

        let fields: Vec<&[u8]> = bytes.strip_suffix(&[0])?.split(|&byte| byte == 0).collect();
        let identity = |fields: &[&[u8]]| {
            let &[device, inode, len, modified, modified_nanos] = fields else {
                return None;
            };
            Some(FileIdentity {
                device: number(device)?,
                inode: number(inode)?,
                len: number(len)?,
                modified: number(modified)?,
                modified_nanos: number(modified_nanos)?,
            })
        };
        let [
            header,
            source,
            destination,
            partial,
            ref identities @ ..,
            partial_device,
            partial_inode,
            confirmed,
            verify,
        ] = fields[..]
        else {
            return None;
        };
        let (source_identity, placeholder) = identities.split_at_checked(5)?;
        if header != HEADER.as_bytes() {
            return None;
        }
        Some(Self {
            record: record.to_path_buf(),
            source: path(source),
            source_identity: identity(source_identity)?,
            destination: path(destination),
            placeholder: identity(placeholder)?,
            partial: path(partial),
            partial_identity: (number(partial_device)?, number(partial_inode)?),
            confirmed: number(confirmed)?,
            verify: match verify {
                b"0" => false,
                b"1" => true,
                _ => return None,
            },
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Why a partly copied file cannot be continued and has to be copied from the start.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct Restart(String);

fn restart(kind: io::ErrorKind, reason: String) -> io::Error {
    io::Error::new(kind, Restart(reason))
}

fn source_changed() -> io::Error {
    restart(io::ErrorKind::InvalidData, fl!("copy-source-changed"))
}

fn partial_changed() -> io::Error {
    restart(io::ErrorKind::InvalidData, fl!("partial-copy-changed"))
}

/// Removes the file at `path` if `ours` says so. Nothing being there is no failure.
fn remove_if(path: &Path, ours: impl FnOnce(&Metadata) -> bool) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if ours(&metadata) => fs::remove_file(path),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn folder_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| invalid("a file without a folder"))
}

/// Fails unless the first `len` bytes of `copy` are those of `source`.
pub(super) fn check_same_start(
    source: &File,
    copy: &File,
    len: u64,
    controller: &Controller,
) -> io::Result<()> {
    let mut expected = vec![0; CHUNK];
    let mut found = vec![0; CHUNK];
    let mut offset = 0;
    while offset < len {
        wait_or_stop(controller).map_err(io::Error::other)?;
        let count = (len - offset).min(CHUNK as u64) as usize;
        source.read_exact_at(&mut expected[..count], offset)?;
        copy.read_exact_at(&mut found[..count], offset)?;
        if expected[..count] != found[..count] {
            return Err(invalid("the copied bytes differ from the source"));
        }
        offset += count as u64;
    }
    Ok(())
}

/// Gives the finished copy the permissions and times of its source, as far as the filesystem
/// allows.
fn keep_attributes(copy: &File, source: &Metadata, path: &Path) {
    if let Err(err) = copy.set_permissions(source.permissions()) {
        log::warn!("failed to set permissions for {}: {err}", path.display());
    }
    let mut times = FileTimes::new();
    if let Ok(time) = source.modified() {
        times = times.set_modified(time);
    }
    if let Ok(time) = source.accessed() {
        times = times.set_accessed(time);
    }
    if let Err(err) = copy.set_times(times) {
        log::warn!("failed to set times for {}: {err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::verify::tamper::flip_a_byte;
    use std::os::unix::fs::PermissionsExt;

    thread_local! {
        static BEFORE_LOCK_OPEN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
        pub(super) static BEFORE_DATA_LOCK_OPEN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn before_lock_open() {
        if let Some(publish) = BEFORE_LOCK_OPEN.with(std::cell::Cell::take) {
            publish();
        }
    }

    /// Bytes confirmed by [`Fixture::interrupted`].
    const CONFIRMED: u64 = 3 * CHUNK as u64 + 100;

    struct Fixture {
        _root: tempfile::TempDir,
        store: PathBuf,
        source: PathBuf,
        folder: PathBuf,
        destination: PathBuf,
        data: Vec<u8>,
    }

    fn fixture() -> Fixture {
        fixture_with_size(7 * CHUNK as u32 + 9)
    }

    fn fixture_with_size(size: u32) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("destination");
        fs::create_dir(&folder).unwrap();
        // Not valid UTF-8, as names on disk may be
        let name = OsStr::from_bytes(b"source \xff\n.bin");
        let source = root.path().join(name);
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &data).unwrap();
        Fixture {
            store: root.path().join("state/checkpoints"),
            source,
            destination: folder.join(name),
            folder,
            data,
            _root: root,
        }
    }

    impl Fixture {
        fn create(&self) -> (Checkpoint, LockedCopy) {
            Checkpoint::create(&self.store, &self.source, &self.destination, false).unwrap()
        }

        /// The checkpoint of a copy that stopped after confirming [`CONFIRMED`] bytes.
        fn interrupted(&self) -> Checkpoint {
            let (mut checkpoint, file) = self.create();
            file.write_all_at(&self.data[..CONFIRMED as usize], 0)
                .unwrap();
            checkpoint.confirm(&file, CONFIRMED).unwrap();
            checkpoint
        }

        /// That nothing of the copy is under the destination's name, which is still held.
        fn assert_unpublished(&self) {
            assert_eq!(fs::read(&self.destination).unwrap(), b"");
        }

        /// That nothing was published, and the partial file and the record are as they were.
        fn assert_refused(&self, checkpoint: &Checkpoint) {
            let record = fs::read(checkpoint.record()).unwrap();
            let partial = fs::read(&checkpoint.partial).unwrap();

            assert!(reload(checkpoint).is_err());
            assert!(complete(checkpoint).is_err());

            self.assert_unpublished();
            assert_eq!(fs::read(checkpoint.record()).unwrap(), record);
            assert_eq!(fs::read(&checkpoint.partial).unwrap(), partial);
        }

        /// That the destination is the whole source and nothing else is left.
        fn assert_completed(&self) {
            assert_eq!(fs::read(&self.destination).unwrap(), self.data);
            assert_eq!(fs::read(&self.source).unwrap(), self.data);
            assert_eq!(entries(&self.folder), 1);
            assert_eq!(entries(&self.store), 0);
        }
    }

    fn reload(checkpoint: &Checkpoint) -> io::Result<(LockedCopy, u64)> {
        Checkpoint::load(checkpoint.record())?.resume(&Controller::default())
    }

    fn complete(checkpoint: &Checkpoint) -> io::Result<()> {
        Checkpoint::load(checkpoint.record())?.complete(&Controller::default(), |_| {})
    }

    fn entries(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    fn open_to_change(path: &Path) -> File {
        OpenOptions::new().write(true).open(path).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_reopened_copy_completes_byte_for_byte() {
        let fixture = fixture();
        fs::set_permissions(&fixture.source, fs::Permissions::from_mode(0o640)).unwrap();
        let checkpoint = fixture.interrupted();
        // Written but not confirmed when the copy stopped, even past the end of the source
        open_to_change(&checkpoint.partial)
            .write_all_at(&vec![0xee; fixture.data.len()], CONFIRMED)
            .unwrap();

        let mut progress = Vec::new();
        Checkpoint::load(checkpoint.record())
            .unwrap()
            .complete(&Controller::default(), |bytes| progress.push(bytes))
            .unwrap();

        fixture.assert_completed();
        // The confirmed bytes were not copied again
        assert_eq!(progress.first(), Some(&CONFIRMED));
        assert_eq!(progress.last(), Some(&(fixture.data.len() as u64)));
        assert_eq!(mode(&fixture.destination), 0o640);
        let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(modified(&fixture.destination), modified(&fixture.source));
    }

    #[test]
    fn a_copy_stopped_while_completing_continues_from_a_later_record() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let controller = Controller::default();
        let stop_at = CONFIRMED + CONFIRM_EVERY;

        let stopped =
            Checkpoint::load(checkpoint.record())
                .unwrap()
                .complete(&controller, |bytes| {
                    if bytes >= stop_at {
                        controller.cancel();
                    }
                });

        assert!(stopped.is_err());
        fixture.assert_unpublished();
        assert!(reload(&checkpoint).unwrap().1 >= stop_at);

        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn a_copy_of_nothing_yet_or_of_an_empty_file_completes() {
        let mut fixture = fixture();
        let (checkpoint, file) = fixture.create();
        drop(file);
        complete(&checkpoint).unwrap();
        fixture.assert_completed();

        fs::remove_file(&fixture.destination).unwrap();
        fs::write(&fixture.source, b"").unwrap();
        fixture.data.clear();
        let (checkpoint, file) = fixture.create();
        drop(file);
        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn changed_partial_data_is_not_reused() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let file = open_to_change(&checkpoint.partial);

        // One byte, in the first piece compared and in the last one
        for offset in [0, CONFIRMED - 1] {
            let byte = fixture.data[offset as usize];
            file.write_all_at(&[byte ^ 1], offset).unwrap();
            fixture.assert_refused(&checkpoint);
            file.write_all_at(&[byte], offset).unwrap();
        }

        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn a_changed_source_is_not_reused() {
        type Change = fn(&Path);
        let changes: [(&str, Change); 4] = [
            ("longer", |source| {
                let file = open_to_change(source);
                let len = file.metadata().unwrap().len();
                file.write_all_at(b"more", len).unwrap();
            }),
            ("written again", |source| {
                let file = File::options().write(true).open(source).unwrap();
                file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }),
            ("another file with the same size and time", |source| {
                let other = source.with_file_name("other");
                fs::copy(source, &other).unwrap();
                let modified = fs::metadata(source).unwrap().modified().unwrap();
                open_to_change(&other).set_modified(modified).unwrap();
                fs::rename(&other, source).unwrap();
            }),
            // Only reading the source can tell
            ("a byte changed with size and time kept", flip_a_byte),
        ];

        for (name, change) in changes {
            let mut fixture = fixture();
            // So that the changed byte is among the confirmed ones
            fixture.data.truncate(4 * CHUNK);
            fs::write(&fixture.source, &fixture.data).unwrap();
            let checkpoint = fixture.interrupted();

            change(&fixture.source);

            eprintln!("source {name}");
            fixture.assert_refused(&checkpoint);
        }
    }

    #[test]
    fn a_source_changed_while_copied_is_not_published() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let source = open_to_change(&fixture.source);

        let result =
            Checkpoint::load(checkpoint.record())
                .unwrap()
                .complete(&Controller::default(), |_| {
                    source.write_all_at(b"changed", 0).unwrap();
                    source
                        .set_modified(std::time::SystemTime::UNIX_EPOCH)
                        .unwrap();
                });

        assert!(result.is_err());
        fixture.assert_unpublished();
        assert!(complete(&checkpoint).is_err());
        fixture.assert_unpublished();
    }

    #[test]
    fn a_partial_file_replaced_while_copied_is_not_published() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let aside = fixture.folder.join("aside");

        let result =
            Checkpoint::load(checkpoint.record())
                .unwrap()
                .complete(&Controller::default(), |_| {
                    if !aside.exists() {
                        fs::rename(&checkpoint.partial, &aside).unwrap();
                        fs::write(&checkpoint.partial, "theirs").unwrap();
                    }
                });

        assert!(result.is_err());
        fixture.assert_unpublished();
        assert_eq!(fs::read(&checkpoint.partial).unwrap(), b"theirs");
    }

    #[test]
    fn an_existing_destination_is_not_replaced() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        fs::write(&fixture.destination, "theirs").unwrap();

        let err = complete(&checkpoint).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&fixture.destination).unwrap(), b"theirs");

        // Also one that appears while the rest is copied
        fs::remove_file(&fixture.destination).unwrap();
        let err = Checkpoint::load(checkpoint.record())
            .unwrap()
            .complete(&Controller::default(), |_| {
                fs::write(&fixture.destination, "theirs").unwrap();
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&fixture.destination).unwrap(), b"theirs");

        fs::remove_file(&fixture.destination).unwrap();
        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    /// Stopped between publishing and removing the record: the partial file was renamed, or
    /// where that cannot be done safely, linked and not yet unlinked.
    #[test]
    fn a_published_copy_with_its_record_left_is_finished() {
        for linked in [false, true] {
            let fixture = fixture();
            fs::set_permissions(&fixture.source, fs::Permissions::from_mode(0o400)).unwrap();
            let checkpoint = fixture.interrupted();
            open_to_change(&checkpoint.partial)
                .write_all_at(&fixture.data[CONFIRMED as usize..], CONFIRMED)
                .unwrap();
            if linked {
                // Linked only where the name was free
                fs::remove_file(&fixture.destination).unwrap();
                fs::hard_link(&checkpoint.partial, &fixture.destination).unwrap();
            } else {
                fs::rename(&checkpoint.partial, &fixture.destination).unwrap();
            }
            // A file in place is not given out to be written
            assert!(reload(&checkpoint).is_err());

            complete(&checkpoint).unwrap();

            fixture.assert_completed();
            assert_eq!(mode(&fixture.destination), 0o400);
        }
    }

    #[test]
    fn a_published_copy_changed_since_is_left_alone() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        fs::rename(&checkpoint.partial, &fixture.destination).unwrap();

        // Shorter than the source, then as long with other content
        assert!(complete(&checkpoint).is_err());
        let other = vec![0xee; fixture.data.len()];
        open_to_change(&fixture.destination)
            .write_all_at(&other, 0)
            .unwrap();
        assert!(complete(&checkpoint).is_err());

        assert_eq!(fs::read(&fixture.destination).unwrap(), other);
        assert_eq!(entries(&fixture.store), 2);
    }

    #[test]
    fn a_copy_still_being_written_is_not_resumed() {
        let fixture = fixture();
        let (checkpoint, file) = fixture.create();

        assert!(reload(&checkpoint).is_err());
        assert!(complete(&checkpoint).is_err());
        drop(file);

        let resumed = reload(&checkpoint).unwrap();
        assert!(reload(&checkpoint).is_err());
        drop(resumed);
        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn the_partial_file_and_the_record_are_private() {
        let fixture = fixture();
        let (checkpoint, file) = fixture.create();
        drop(file);

        assert_eq!(checkpoint.partial.parent(), Some(&*fixture.folder));
        let name = checkpoint.partial.file_name().unwrap().as_bytes();
        assert!(name.starts_with(b"."));
        assert_eq!(mode(&checkpoint.partial), 0o600);
        assert_eq!(mode(checkpoint.record()), 0o600);
        assert_eq!(mode(&checkpoint.lock_path()), 0o600);
        assert_eq!(mode(&fixture.store), 0o700);
        assert_eq!(reload(&checkpoint).unwrap().1, 0);
    }

    #[test]
    fn bytes_beyond_the_partial_file_are_not_confirmed() {
        let fixture = fixture();
        let mut checkpoint = fixture.interrupted();
        let file = open_to_change(&checkpoint.partial);

        assert!(checkpoint.confirm(&file, CONFIRMED + 1).is_err());
        assert_eq!(reload(&checkpoint).unwrap().1, CONFIRMED);

        // Another file cannot stand in for the partial one, however long
        let other = File::open(&fixture.source).unwrap();
        assert!(checkpoint.confirm(&other, CONFIRMED + 1).is_err());
        assert_eq!(reload(&checkpoint).unwrap().1, CONFIRMED);
    }

    #[test]
    fn a_shortened_replaced_or_missing_partial_file_is_not_resumed() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let file = open_to_change(&checkpoint.partial);

        file.set_len(CONFIRMED - 1).unwrap();
        fixture.assert_refused(&checkpoint);
        file.write_all_at(
            &fixture.data[CONFIRMED as usize - 1..CONFIRMED as usize],
            CONFIRMED - 1,
        )
        .unwrap();
        assert!(reload(&checkpoint).is_ok());

        let moved = fixture.folder.join("moved");
        fs::rename(&checkpoint.partial, &moved).unwrap();
        assert!(reload(&checkpoint).is_err());
        std::os::unix::fs::symlink(&moved, &checkpoint.partial).unwrap();
        assert!(reload(&checkpoint).is_err());
        fs::remove_file(&checkpoint.partial).unwrap();
        fs::write(&checkpoint.partial, &fixture.data).unwrap();
        fixture.assert_refused(&checkpoint);

        checkpoint.discard().unwrap();
        assert_eq!(fs::read(&checkpoint.partial).unwrap(), fixture.data);
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn a_gone_source_is_not_resumed_and_its_checkpoint_can_be_discarded() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();

        fs::remove_file(&fixture.source).unwrap();
        fixture.assert_refused(&checkpoint);

        let loaded = Checkpoint::load(checkpoint.record()).unwrap();
        loaded.discard().unwrap();
        loaded.discard().unwrap();
        assert_eq!(entries(&fixture.folder), 0);
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn a_cut_off_record_is_refused_and_an_unfinished_save_is_ignored() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let saved = fs::read(checkpoint.record()).unwrap();

        // What a process stopped before replacing the record leaves beside it
        fs::write(fixture.store.join(".tmpLeft"), &saved[..saved.len() / 2]).unwrap();
        assert_eq!(reload(&checkpoint).unwrap().1, CONFIRMED);

        for len in 0..saved.len() {
            fs::write(checkpoint.record(), &saved[..len]).unwrap();
            assert!(Checkpoint::load(checkpoint.record()).is_err(), "{len}");
        }
    }

    #[test]
    fn only_copies_that_nothing_is_writing_are_listed() {
        let fixture = fixture();
        assert_eq!(interrupted(&fixture.store), []);
        let (checkpoint, file) = fixture.create();
        fs::write(fixture.store.join("damaged.checkpoint"), "half").unwrap();
        fs::write(fixture.store.join("unrelated"), "mine").unwrap();

        assert_eq!(interrupted(&fixture.store), []);
        drop(file);

        let listed = InterruptedCopy {
            record: checkpoint.record().to_path_buf(),
            source: fixture.source.clone(),
            destination: fixture.destination.clone(),
            copied: 0,
            size: fixture.data.len() as u64,
            verify: false,
            tree: None,
        };
        assert_eq!(interrupted(&fixture.store), [listed]);
        assert_eq!(entries(&fixture.store), 4);
    }

    #[test]
    fn publishing_keeps_a_live_copy_locked_during_discard_and_listing() {
        for (list, reuse_name) in [(false, false), (true, false), (false, true), (true, true)] {
            let fixture = fixture_with_size(6);
            let (checkpoint, file) = fixture.create();
            file.write_all_at(&fixture.data, 0).unwrap();
            let publishing = checkpoint.clone();
            BEFORE_LOCK_OPEN.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    publishing.publish().unwrap();
                    if reuse_name {
                        std::os::unix::fs::symlink(publishing.source(), publishing.partial())
                            .unwrap();
                    }
                })));
            });

            // Publish after the checkpoint is loaded but before its lock is probed.
            if list {
                assert!(interrupted(&fixture.store).is_empty());
            } else {
                let err = checkpoint.discard_interrupted().unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            }
            assert!(checkpoint.record().exists());
            assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.data);

            drop(file);
            assert_eq!(interrupted(&fixture.store)[0].record, checkpoint.record());
            assert_eq!(
                checkpoint.discard_interrupted().unwrap(),
                reuse_name.then(|| checkpoint.partial().to_path_buf())
            );
            assert!(!checkpoint.record().exists());
            if reuse_name {
                assert_eq!(fs::read_link(checkpoint.partial()).unwrap(), fixture.source);
            } else {
                assert!(!checkpoint.partial().exists());
            }
            assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.data);
        }
    }

    #[test]
    fn renaming_the_destination_folder_keeps_a_live_copy_locked() {
        for list in [false, true] {
            let fixture = fixture_with_size(6);
            let (checkpoint, file) = fixture.create();
            file.write_all_at(&fixture.data, 0).unwrap();
            let away = fixture.folder.with_file_name("away");
            BEFORE_LOCK_OPEN.with(|hook| {
                let (folder, away) = (fixture.folder.clone(), away.clone());
                hook.replace(Some(Box::new(move || fs::rename(folder, away).unwrap())));
            });

            let blocked = io::ErrorKind::WouldBlock;
            if list {
                assert!(interrupted(&fixture.store).is_empty());
            } else {
                assert_eq!(
                    checkpoint.discard_interrupted().unwrap_err().kind(),
                    blocked
                );
            }
            assert!(!fixture.folder.exists());
            assert!(checkpoint.record().exists());
            assert_eq!(reload(&checkpoint).unwrap_err().kind(), blocked);

            drop(file);
            assert_eq!(interrupted(&fixture.store)[0].record, checkpoint.record());
            assert_eq!(
                checkpoint.discard_interrupted().unwrap(),
                Some(checkpoint.partial.clone())
            );
            assert_eq!(entries(&fixture.store), 0);
            assert_eq!(
                fs::read(away.join(checkpoint.partial.file_name().unwrap())).unwrap(),
                fixture.data
            );
        }
    }

    #[test]
    fn a_legacy_probe_that_loses_the_data_inode_refuses_recovery() {
        for list in [false, true] {
            let fixture = fixture_with_size(6);
            let (checkpoint, file) = fixture.create();
            drop(file);
            fs::remove_file(checkpoint.lock_path()).unwrap();
            let file =
                LockedFile::acquire(open_to_change(checkpoint.partial()), File::try_lock).unwrap();
            file.write_all_at(&fixture.data, 0).unwrap();

            let away = fixture.folder.with_file_name("away");
            let (folder, moved) = (fixture.folder.clone(), away.clone());
            BEFORE_DATA_LOCK_OPEN.set(Some(Box::new(move || fs::rename(folder, moved).unwrap())));

            // The legacy holder keeps its flock when the probe loses the pathname.
            let blocked = io::ErrorKind::WouldBlock;
            if list {
                assert!(interrupted(&fixture.store).is_empty());
            } else {
                assert_eq!(
                    checkpoint.discard_interrupted().unwrap_err().kind(),
                    blocked
                );
            }
            assert!(!fixture.folder.exists());
            assert!(checkpoint.record().exists());
            assert_eq!(
                fs::read(away.join(checkpoint.partial.file_name().unwrap())).unwrap(),
                fixture.data
            );

            fs::rename(away, &fixture.folder).unwrap();
            assert_eq!(reload(&checkpoint).unwrap_err().kind(), blocked);
            drop(file);

            assert_eq!(interrupted(&fixture.store)[0].record, checkpoint.record());
            assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
            assert_eq!(entries(&fixture.store), 0);
            assert_eq!(entries(&fixture.folder), 0);
            assert_eq!(fs::read(&fixture.source).unwrap(), fixture.data);
        }
    }

    #[test]
    fn older_checkpoints_without_a_store_lock_can_be_resumed_or_discarded() {
        for resume in [false, true] {
            let fixture = fixture_with_size(6);
            let (checkpoint, file) = fixture.create();
            drop(file);
            fs::remove_file(checkpoint.lock_path()).unwrap();
            assert_eq!(interrupted(&fixture.store)[0].record, checkpoint.record());

            if resume {
                complete(&checkpoint).unwrap();
                fixture.assert_completed();
            } else {
                assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
                assert_eq!(entries(&fixture.store), 0);
            }
        }
    }

    #[test]
    fn cancelling_resume_preserves_progress_confirmed_during_lock_retry() {
        let fixture = fixture_with_size(6);
        let (mut checkpoint, file) = fixture.create();
        let mut waiting = Checkpoint::load(checkpoint.record()).unwrap();
        let prefix = fixture.data[..3].to_vec();

        super::super::checkpoint_lock::on_contention(move || {
            file.write_all_at(&prefix, 0).unwrap();
            checkpoint.confirm(&file, prefix.len() as u64).unwrap();
            drop(file);
        });

        let controller = Controller::default();
        let mut progress = Vec::new();
        let stopped = waiting.complete(&controller, |bytes| {
            progress.push(bytes);
            controller.cancel();
        });
        assert!(stopped.is_err());
        assert_eq!(progress, [3]);
        assert_eq!(fs::read(waiting.partial()).unwrap(), &fixture.data[..3]);
        fixture.assert_unpublished();
        assert_eq!(reload(&waiting).unwrap().1, 3);
        complete(&waiting).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn resume_with_a_checkpoint_removed_during_lock_retry_is_refused() {
        let fixture = fixture_with_size(6);
        fs::set_permissions(&fixture.source, fs::Permissions::from_mode(0o640)).unwrap();
        let (checkpoint, file) = fixture.create();
        file.write_all_at(&fixture.data, 0).unwrap();
        checkpoint.publish().unwrap();
        fs::set_permissions(&fixture.destination, fs::Permissions::from_mode(0o600)).unwrap();
        let mut stale = Checkpoint::load(checkpoint.record()).unwrap();

        // Finish the publisher's last step once Resume has found the checkpoint locked.
        super::super::checkpoint_lock::on_contention(move || {
            checkpoint.discard().unwrap();
            drop(file);
        });
        let err = stale.complete(&Controller::default(), |_| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!stale.record().exists());
        assert_eq!(mode(&fixture.destination), 0o600);
        assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.data);
    }

    #[test]
    fn discard_leaves_no_lock_if_the_record_disappears_before_open() {
        let fixture = fixture_with_size(6);
        let (checkpoint, file) = fixture.create();
        let removing = checkpoint.clone();
        BEFORE_LOCK_OPEN.with(|hook| {
            hook.replace(Some(Box::new(move || {
                removing.discard().unwrap();
                drop(file);
            })));
        });

        assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
        assert_eq!(entries(&fixture.store), 0);
        assert_eq!(entries(&fixture.folder), 0);
    }

    #[test]
    fn discarding_removes_only_the_copy_and_not_while_it_is_written() {
        let fixture = fixture();
        let (checkpoint, file) = fixture.create();
        let neighbor = fixture.folder.join(".astrofarer-neighbor.part");
        fs::write(&neighbor, "mine").unwrap();

        let err = checkpoint.discard_interrupted().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(checkpoint.partial.exists() && checkpoint.record().exists());
        drop(file);

        assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
        assert_eq!(entries(&fixture.folder), 1);
        assert_eq!(fs::read(&neighbor).unwrap(), b"mine");
        assert_eq!(entries(&fixture.store), 0);
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.data);
    }

    #[test]
    fn discarding_leaves_what_it_cannot_tell_to_be_the_copy_and_says_so() {
        // Another file took the name
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        fs::rename(&checkpoint.partial, fixture.folder.join("aside")).unwrap();
        fs::write(&checkpoint.partial, "theirs").unwrap();
        assert_eq!(
            checkpoint.discard_interrupted().unwrap(),
            Some(checkpoint.partial.clone())
        );
        assert_eq!(fs::read(&checkpoint.partial).unwrap(), b"theirs");
        assert_eq!(entries(&fixture.folder), 2);
        assert_eq!(entries(&fixture.store), 0);

        // The folder is gone, as with a drive that is not connected
        let checkpoint = fixture.interrupted();
        let away = fixture.folder.with_file_name("away");
        fs::rename(&fixture.folder, &away).unwrap();
        assert_eq!(
            checkpoint.discard_interrupted().unwrap(),
            Some(checkpoint.partial.clone())
        );
        // What was aside, theirs, the partial file and the one holding the destination's name
        assert_eq!(entries(&away), 4);
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn discarding_a_published_copy_keeps_it() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        fs::rename(&checkpoint.partial, &fixture.destination).unwrap();

        assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
        assert!(fixture.destination.exists());
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn the_destination_name_is_held_until_the_copy_has_it() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        fixture.assert_unpublished();
        // Nothing else gets a checkpoint for the name, and trying leaves nothing behind
        let err = Checkpoint::create(&fixture.store, &fixture.source, &fixture.destination, false)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(entries(&fixture.folder), 2);
        assert_eq!(entries(&fixture.store), 2);

        // A name freed meanwhile is taken by the finished copy
        fs::remove_file(&fixture.destination).unwrap();
        complete(&checkpoint).unwrap();
        fixture.assert_completed();
    }

    #[test]
    fn another_empty_file_under_the_destination_name_is_neither_replaced_nor_discarded() {
        let fixture = fixture();
        let checkpoint = fixture.interrupted();
        let other = fixture.folder.with_file_name("other");
        File::create(&other)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        fs::rename(&other, &fixture.destination).unwrap();

        let err = complete(&checkpoint).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            checkpoint.publish().unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(checkpoint.discard_interrupted().unwrap(), None);

        fixture.assert_unpublished();
        assert_eq!(entries(&fixture.folder), 1);
    }

    #[test]
    fn a_held_name_written_to_or_touched_is_not_replaced() {
        for written in [false, true] {
            let fixture = fixture();
            let checkpoint = fixture.interrupted();
            let held = open_to_change(&fixture.destination);
            if written {
                held.write_all_at(b"theirs", 0).unwrap();
            } else {
                held.set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }
            let expected: &[u8] = if written { b"theirs" } else { b"" };

            let err = checkpoint.publish().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&fixture.destination).unwrap(), expected);
            assert_eq!(
                fs::read(&checkpoint.partial).unwrap(),
                fixture.data[..CONFIRMED as usize]
            );
            assert_eq!(checkpoint.discard_interrupted().unwrap(), None);
            assert_eq!(fs::read(&fixture.destination).unwrap(), expected);
            assert_eq!(entries(&fixture.folder), 1);
            assert_eq!(entries(&fixture.store), 0);
        }
    }

    #[test]
    fn only_a_regular_file_gets_a_checkpoint() {
        let fixture = fixture();
        let link = fixture.folder.with_file_name("link");
        std::os::unix::fs::symlink(&fixture.source, &link).unwrap();

        for source in [&link, &fixture.folder] {
            assert!(
                Checkpoint::create(&fixture.store, source, &fixture.destination, false).is_err()
            );
        }
        assert_eq!(entries(&fixture.folder), 0);
    }
}
