// SPDX-License-Identifier: GPL-3.0-only

//! The saved record of a copy of several files, so that it can be continued.
//!
//! It is kept beside the records of single files and names what was to be copied where. Each
//! file adds an entry before a new name is written and another once it is in place. A copy that
//! ends removes the record, so one whose copy is not running was interrupted. A copy whose storage
//! was disconnected keeps it too, and one that had none is recorded then, for retrying it. The
//! mount points the copy used are recorded, so that it is not continued while one is missing.
//!
//! An entry is not proof that a file is copied: files change, and an entry can outlive data that
//! never reached storage. Continuing the copy [compares](compare) every file that is there with
//! its source. The entries only tell which of the files that differ are the job's own to write
//! again: a copy not touched since it was made, and the start of one that was being written.
//! Entries are written without waiting for storage; losing some only means being asked more. A
//! cut off entry is dropped, with what follows it.
//!
//! Whoever writes to a record holds a lock on it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::Controller;
use super::copy_checkpoint::{self, FileIdentity, check_same_start};
use super::verify;

/// First field of a record. The number changes with the fields.
const HEADER: &str = "astrofarer-tree-copy 1";

const EXTENSION: &str = "tree";

/// What was last recorded about one file of the job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    /// The name it is copied to, which a conflict may have chosen
    pub(super) copy: PathBuf,
    /// The copy as it was once it was in place. `None` while it was being written.
    pub(super) done: Option<FileIdentity>,
}

/// The content of a record.
#[derive(Debug)]
pub(crate) struct Journal {
    /// Whether the copies are to be compared with their sources
    pub(crate) verify: bool,
    /// What was to be copied, as pairs of source and destination
    pub(crate) items: Vec<(PathBuf, PathBuf)>,
    /// Mount points below which sources or destinations are
    pub(crate) mounts: Vec<PathBuf>,
    /// By source and the destination planned for it
    entries: HashMap<(PathBuf, PathBuf), Entry>,
}

impl Journal {
    pub(super) fn entry(&self, source: &Path, planned: &Path) -> Option<&Entry> {
        self.entries
            .get(&(source.to_path_buf(), planned.to_path_buf()))
    }

    /// Whether this job was writing `copy` from `source`.
    pub(super) fn claims(&self, source: &Path, copy: &Path) -> bool {
        self.entries
            .iter()
            .any(|((from, _), entry)| from == source && entry.copy == copy)
    }

    /// Files recorded as copied.
    pub(crate) fn copied(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.done.is_some())
            .count()
    }

    /// The record and the length of what could be read of it.
    fn decode(bytes: &[u8]) -> Option<(Self, usize)> {
        let mut fields = Fields { bytes, read: 0 };
        if fields.next()? != HEADER.as_bytes() {
            return None;
        }
        let verify = match fields.next()? {
            b"0" => false,
            b"1" => true,
            _ => return None,
        };
        let count: usize = fields.number()?;
        let mut items = Vec::new();
        for _ in 0..count {
            items.push((fields.path()?, fields.path()?));
        }
        let mut entries = HashMap::new();
        let mut mounts = Vec::new();
        let mut valid = fields.read;
        while let Some(line) = fields.line() {
            match line {
                Line::File(key, entry) => {
                    entries.insert(key, entry);
                }
                Line::Mount(path) => mounts.push(path),
            }
            valid = fields.read;
        }
        let journal = Self {
            verify,
            items,
            mounts,
            entries,
        };
        Some((journal, valid))
    }
}

/// What is added to a record after its start.
enum Line {
    File((PathBuf, PathBuf), Entry),
    Mount(PathBuf),
}

/// The fields of a record. Every one ends with a NUL byte, which no path contains.
struct Fields<'a> {
    bytes: &'a [u8],
    read: usize,
}

impl<'a> Fields<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        let rest = &self.bytes[self.read..];
        let len = rest.iter().position(|&byte| byte == 0)?;
        self.read += len + 1;
        Some(&rest[..len])
    }

    fn number<T: std::str::FromStr>(&mut self) -> Option<T> {
        std::str::from_utf8(self.next()?).ok()?.parse().ok()
    }

    fn path(&mut self) -> Option<PathBuf> {
        let field = self.next()?;
        (!field.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(field)))
    }

    fn line(&mut self) -> Option<Line> {
        let done = match self.next()? {
            b"mounted" => return self.path().map(Line::Mount),
            b"writing" => false,
            b"copied" => true,
            _ => return None,
        };
        let key = (self.path()?, self.path()?);
        let copy = self.path()?;
        let done = if done {
            Some(FileIdentity {
                device: self.number()?,
                inode: self.number()?,
                len: self.number()?,
                modified: self.number()?,
                modified_nanos: self.number()?,
            })
        } else {
            None
        };
        Some(Line::File(key, Entry { copy, done }))
    }
}

fn encode<'a>(fields: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in fields {
        bytes.extend_from_slice(field);
        bytes.push(0);
    }
    bytes
}

/// A record open for writing.
#[derive(Debug)]
pub(crate) struct TreeRecord {
    path: PathBuf,
    /// Locked, which tells that the copy is running
    file: File,
    /// Length of what is written
    len: u64,
    pub(crate) journal: Journal,
}

impl TreeRecord {
    /// Records the start of a copy of `items`, whose paths are absolute.
    pub(super) fn create(
        store: &Path,
        items: &[(PathBuf, PathBuf)],
        verify: bool,
    ) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(store)?;
        let count = items.len().to_string();
        let paths = items
            .iter()
            .flat_map(|(from, to)| [from, to])
            .map(|path| path.as_os_str().as_bytes());
        let bytes = encode(
            [
                HEADER.as_bytes(),
                if verify { b"1" } else { b"0" },
                count.as_bytes(),
            ]
            .into_iter()
            .chain(paths),
        );

        // Complete and locked before it has the name of a record
        let staged = tempfile::Builder::new().prefix("job-").tempfile_in(store)?;
        staged.as_file().try_lock()?;
        staged.as_file().write_all_at(&bytes, 0)?;
        staged.as_file().sync_all()?;
        let path = staged.path().with_extension(EXTENSION);
        let file = staged.persist_noclobber(&path)?;
        File::open(store)?.sync_all()?;
        Ok(Self {
            path,
            file,
            len: bytes.len() as u64,
            journal: Journal {
                verify,
                items: items.to_vec(),
                mounts: Vec::new(),
                entries: HashMap::new(),
            },
        })
    }

    /// Opens the record of an interrupted copy. Fails with `WouldBlock` while it is running.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        file.try_lock()?;
        // Whoever held the lock before may have removed it
        let (there, opened) = (fs::symlink_metadata(path)?, file.metadata()?);
        if (there.dev(), there.ino()) != (opened.dev(), opened.ino()) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let (journal, len) = Journal::decode(&bytes).ok_or_else(damaged)?;
        file.set_len(len as u64)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            len: len as u64,
            journal,
        })
    }

    /// Records that the new name `copy` is about to be written from `source`.
    pub(super) fn writing(&mut self, source: &Path, planned: &Path, copy: &Path) {
        self.append(source, planned, copy, None);
    }

    /// Records that `copy` is in place.
    pub(super) fn copied(&mut self, source: &Path, planned: &Path, copy: &Path) {
        match fs::symlink_metadata(copy) {
            Ok(metadata) => {
                self.append(source, planned, copy, Some(FileIdentity::from(&metadata)));
            }
            Err(err) => log::warn!("failed to record the copy {}: {err}", copy.display()),
        }
    }

    /// Records a mount point that continuing the copy needs.
    pub(super) fn mounted(&mut self, path: &Path) {
        let bytes = encode([b"mounted".as_slice(), path.as_os_str().as_bytes()]);
        if self.write(&bytes, path) {
            self.journal.mounts.push(path.to_path_buf());
        }
    }

    fn write(&mut self, bytes: &[u8], about: &Path) -> bool {
        if let Err(err) = self.file.write_all_at(bytes, self.len) {
            log::warn!("failed to record the copy {}: {err}", about.display());
            // So that later entries can still be read
            _ = self.file.set_len(self.len);
            return false;
        }
        self.len += bytes.len() as u64;
        true
    }

    /// An entry that cannot be saved only means that less is known when continuing.
    fn append(&mut self, source: &Path, planned: &Path, copy: &Path, done: Option<FileIdentity>) {
        let numbers = done.map(|file| {
            [
                file.device.to_string(),
                file.inode.to_string(),
                file.len.to_string(),
                file.modified.to_string(),
                file.modified_nanos.to_string(),
            ]
        });
        let tag: &[u8] = if done.is_some() {
            b"copied"
        } else {
            b"writing"
        };
        let paths = [source, planned, copy].map(|path| path.as_os_str().as_bytes());
        let bytes = encode(
            [tag]
                .into_iter()
                .chain(paths)
                .chain(numbers.iter().flatten().map(String::as_bytes)),
        );
        if !self.write(&bytes, copy) {
            return;
        }
        let entry = Entry {
            copy: copy.to_path_buf(),
            done,
        };
        self.journal
            .entries
            .insert((source.to_path_buf(), planned.to_path_buf()), entry);
    }

    pub(super) fn remove(self) -> io::Result<()> {
        fs::remove_file(&self.path)?;
        match self.path.parent() {
            Some(store) => File::open(store)?.sync_all(),
            None => Ok(()),
        }
    }
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged copy record")
}

/// A record found in the folder of records.
pub(super) struct Found {
    pub(super) path: PathBuf,
    pub(super) journal: Journal,
    pub(super) running: bool,
}

/// The records in `store`. Ones that cannot be read are left where they are.
pub(super) fn all(store: &Path) -> Vec<Found> {
    let Ok(entries) = fs::read_dir(store) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension() != Some(OsStr::new(EXTENSION)) {
                return None;
            }
            let load = || -> io::Result<_> {
                let mut file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&path)?;
                // Looked at first: a copy that ends meanwhile removes its record
                let running = matches!(file.try_lock_shared(), Err(fs::TryLockError::WouldBlock));
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                let (journal, _) = Journal::decode(&bytes).ok_or_else(damaged)?;
                Ok((journal, running))
            };
            match load() {
                Ok((journal, running)) => Some(Found {
                    path,
                    journal,
                    running,
                }),
                Err(err) => {
                    log::warn!("failed to load {}: {err}", path.display());
                    None
                }
            }
        })
        .collect()
}

/// How what is under the name of a copy compares with its source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Content {
    Same,
    /// Shorter, and the same as far as it goes
    Start,
    Other,
}

/// Reads `copy` against `source`. Only regular files can have the same content; links are not
/// followed. `from_storage` saves the copy first and asks for it to be read back from storage.
/// Blocks; the controller can pause or stop it.
pub(super) fn compare(
    source: &Path,
    copy: &Path,
    from_storage: bool,
    controller: &Controller,
) -> io::Result<Content> {
    let there = fs::symlink_metadata(copy)?;
    let original = fs::symlink_metadata(source)?;
    if !there.is_file() || !original.is_file() || there.len() > original.len() {
        return Ok(Content::Other);
    }
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    };
    let (source, copy) = (open(source)?, open(copy)?);
    if from_storage {
        match copy.sync_all() {
            // Some mounted filesystems cannot be asked to save
            Err(err) if err.kind() != io::ErrorKind::Unsupported => return Err(err),
            _ => {}
        }
        verify::forget_cached(&copy);
    }
    match check_same_start(&source, &copy, there.len(), controller) {
        Err(err) if err.kind() == io::ErrorKind::InvalidData => Ok(Content::Other),
        Err(err) => Err(err),
        Ok(()) if there.len() == original.len() => Ok(Content::Same),
        Ok(()) => Ok(Content::Start),
    }
}

/// Removes an interrupted copy of several files, unless it is running: its record, the partial
/// data of large files, and files cut off while they were written. Whole files stay. Returns the
/// name of partial data that may be left.
pub(super) fn discard(record: &Path) -> io::Result<Option<PathBuf>> {
    let tree = match TreeRecord::open(record) {
        Ok(tree) => tree,
        // Discarded or resumed elsewhere
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut left = None;
    if let Some(store) = record.parent() {
        for file in copy_checkpoint::saved(store) {
            if tree.journal.claims(file.source(), file.destination()) {
                left = file.discard_interrupted()?.or(left);
            }
        }
    }
    let whole: HashSet<&Path> = tree
        .journal
        .entries
        .values()
        .filter(|entry| entry.done.is_some())
        .map(|entry| entry.copy.as_path())
        .collect();
    for ((source, _), entry) in &tree.journal.entries {
        let copy = entry.copy.as_path();
        if entry.done.is_some() || whole.contains(copy) {
            continue;
        }
        // The start of the source and no more: nothing is lost with it
        let removed =
            compare(source, copy, false, &Controller::default()).and_then(
                |content| match content {
                    Content::Start => fs::remove_file(copy),
                    Content::Same | Content::Other => Ok(()),
                },
            );
        if let Err(err) = removed {
            let reachable = copy.parent().is_some_and(Path::is_dir);
            if err.kind() != io::ErrorKind::NotFound || !reachable {
                log::warn!("failed to check {}: {err}", copy.display());
                left = Some(copy.to_path_buf());
            }
        }
    }
    tree.remove()?;
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Flaky: reopening fails with WouldBlock while another test's spawned child briefly shares the lock; see #654"]
    fn a_cut_off_entry_is_dropped_and_later_ones_can_be_added() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("state");
        // Not valid UTF-8, as names on disk may be
        let name = OsStr::from_bytes(b"name \xff\n");
        let source = tmp.path().join(name);
        let [first, second] = ["first", "second"].map(|n| tmp.path().join(n));
        fs::write(&first, "copy").unwrap();
        let items = vec![(source.clone(), first.clone())];
        let mut record = TreeRecord::create(&store, &items, true).unwrap();
        let path = record.path.clone();
        record.writing(&source, &first, &first);
        record.copied(&source, &first, &first);
        assert_eq!(
            TreeRecord::open(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(all(&store)[0].running);
        let whole = fs::read(&path).unwrap();
        record.writing(&source, &second, &second);
        drop(record);

        // The process stopped part way through the last entry
        let bytes = fs::read(&path).unwrap();
        for cut in whole.len()..bytes.len() {
            fs::write(&path, &bytes[..cut]).unwrap();
            let mut record = TreeRecord::open(&path).unwrap();
            assert!(record.journal.verify);
            assert_eq!(record.journal.items, items);
            assert_eq!(record.journal.copied(), 1);
            assert_eq!(record.journal.entry(&source, &second), None);
            record.writing(&source, &second, &second);
            drop(record);
            assert_eq!(fs::read(&path).unwrap(), bytes, "cut at {cut}");
        }
        assert!(!all(&store)[0].running);
    }

    #[test]
    #[ignore = "Flaky: discarding after the record is dropped fails with WouldBlock while another test's spawned child briefly shares the lock; see #654"]
    fn discarding_removes_only_cut_off_files() {
        let tmp = tempfile::tempdir().unwrap();
        let [from, to, store] = ["from", "to", "state"].map(|n| tmp.path().join(n));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let mut record = TreeRecord::create(&store, &[(from.clone(), to.clone())], false).unwrap();
        let path = record.path.clone();
        for (name, left) in [("cut", "ab"), ("whole", "abcd"), ("theirs", "xy")] {
            fs::write(from.join(name), "abcd").unwrap();
            record.writing(&from.join(name), &to.join(name), &to.join(name));
            fs::write(to.join(name), left).unwrap();
        }
        // A copy that was finished is kept even if its source grew since
        fs::write(from.join("done"), "ab").unwrap();
        fs::write(to.join("done"), "ab").unwrap();
        record.copied(&from.join("done"), &to.join("done"), &to.join("done"));
        fs::write(from.join("done"), "abcd").unwrap();

        assert_eq!(
            discard(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(record);
        assert_eq!(discard(&path).unwrap(), None);

        assert!(!to.join("cut").exists());
        for (name, content) in [("whole", "abcd"), ("theirs", "xy"), ("done", "ab")] {
            assert_eq!(fs::read_to_string(to.join(name)).unwrap(), content);
        }
        assert_eq!(fs::read_dir(&from).unwrap().count(), 4);
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        assert_eq!(discard(&path).unwrap(), None);
    }
}
