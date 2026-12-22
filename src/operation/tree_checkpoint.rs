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
//! A large file is written under a name of its own, with its [checkpoint](copy_checkpoint)
//! holding the name with an empty file, so nothing under the name of such a copy is the job's.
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
use super::checkpoint_lock::LockedFile;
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
    /// Whether it was written under another name, while its checkpoint held this one
    pub(super) held: bool,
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
                Line::Taken(key) => {
                    entries.remove(&key);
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
    /// Another file took the name before this job wrote it, which leaves the job no claim to it
    Taken((PathBuf, PathBuf)),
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
        let (done, held) = match self.next()? {
            b"mounted" => return self.path().map(Line::Mount),
            b"taken" => return Some(Line::Taken((self.path()?, self.path()?))),
            b"writing" => (false, false),
            b"holding" => (false, true),
            b"copied" => (true, false),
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
        Some(Line::File(key, Entry { copy, done, held }))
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
    file: LockedFile,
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
        let (file, staged) = tempfile::Builder::new()
            .prefix("job-")
            .tempfile_in(store)?
            .into_parts();
        let file = LockedFile::acquire(file, File::try_lock)?;
        file.write_all_at(&bytes, 0)?;
        file.sync_all()?;
        let path = staged.with_extension(EXTENSION);
        staged.persist_noclobber(&path)?;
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
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let file = LockedFile::acquire(file, File::try_lock)?;
        check_record_name(path, &file)?;
        let mut bytes = Vec::new();
        (&*file).read_to_end(&mut bytes)?;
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
        self.append(source, planned, copy, None, false);
    }

    /// Records that the copy of `source` is about to be written beside `copy`, whose name its
    /// checkpoint holds with an empty file.
    pub(super) fn holding(&mut self, source: &Path, planned: &Path, copy: &Path) {
        self.append(source, planned, copy, None, true);
    }

    /// Records that `copy` is in place.
    pub(super) fn copied(&mut self, source: &Path, planned: &Path, copy: &Path) {
        match fs::symlink_metadata(copy) {
            Ok(metadata) => {
                let done = Some(FileIdentity::from(&metadata));
                self.append(source, planned, copy, done, false);
            }
            Err(err) => log::warn!("failed to record the copy {}: {err}", copy.display()),
        }
    }

    /// Records that something else took the name `copy` before it was written, so that nothing
    /// there is taken for this job's.
    pub(super) fn taken(&mut self, source: &Path, planned: &Path, copy: &Path) {
        let claimed = self
            .journal
            .entry(source, planned)
            .is_some_and(|entry| entry.copy == copy);
        let paths = [source, planned].map(|path| path.as_os_str().as_bytes());
        if claimed && self.write(&encode([b"taken".as_slice(), paths[0], paths[1]]), copy) {
            self.journal
                .entries
                .remove(&(source.to_path_buf(), planned.to_path_buf()));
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
    fn append(
        &mut self,
        source: &Path,
        planned: &Path,
        copy: &Path,
        done: Option<FileIdentity>,
        held: bool,
    ) {
        let numbers = done.map(|file| {
            [
                file.device.to_string(),
                file.inode.to_string(),
                file.len.to_string(),
                file.modified.to_string(),
                file.modified_nanos.to_string(),
            ]
        });
        let tag: &[u8] = match (done, held) {
            (Some(_), _) => b"copied",
            (None, true) => b"holding",
            (None, false) => b"writing",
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
            held,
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

fn check_record_name(path: &Path, file: &File) -> io::Result<()> {
    // Whoever held the lock before may have removed it.
    let (there, opened) = (fs::symlink_metadata(path)?, file.metadata()?);
    if (there.dev(), there.ino()) != (opened.dev(), opened.ino()) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(())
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
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&path)?;
                // Looked at first: a copy that ends meanwhile removes its record
                let lock = LockedFile::acquire(&file, File::try_lock_shared);
                if lock.is_ok() {
                    check_record_name(&path, &file)?;
                }
                let mut bytes = Vec::new();
                (&file).read_to_end(&mut bytes)?;
                let (journal, _) = Journal::decode(&bytes).ok_or_else(damaged)?;
                let running = lock.is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock);
                Ok((journal, running))
            };
            match load() {
                Ok((journal, running)) => Some(Found {
                    path,
                    journal,
                    running,
                }),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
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
        // A held name had only the empty file, which its checkpoint removes
        if entry.done.is_some() || entry.held || whole.contains(copy) {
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
    use std::net::Shutdown;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use copy_checkpoint::{Checkpoint, interrupted};

    const PRE_EXEC_TIMEOUT_MS: libc::c_int = 3_000;

    /// Run an operation after the child inherits the descriptors, before exec closes them.
    fn during_spawn<T>(root: &Path, operation: impl FnOnce() -> T) -> T {
        struct ReleaseChild(UnixStream);

        impl Drop for ReleaseChild {
            fn drop(&mut self) {
                // Closing alone could leave a copy of this socket in another child.
                let _ = self.0.shutdown(Shutdown::Both);
            }
        }

        let (parent, child) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            let release = ReleaseChild(parent);
            scope.spawn(move || {
                let child_fd = child.as_raw_fd();
                let mut command = Command::new(root.join("missing-executable"));
                // SAFETY: the pre-exec hook uses only async-signal-safe syscalls.
                unsafe {
                    command.pre_exec(move || {
                        if libc::write(child_fd, b"x".as_ptr().cast(), 1) != 1 {
                            return Err(io::Error::last_os_error());
                        }
                        // The child may itself hold the peer socket if the parent dies.
                        let mut socket = libc::pollfd {
                            fd: child_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        match libc::poll(&mut socket, 1, PRE_EXEC_TIMEOUT_MS) {
                            // The parent's spawn pipe may be gone, so exit without reporting
                            // an exec error through it.
                            0 => libc::_exit(124),
                            -1 => Err(io::Error::last_os_error()),
                            _ => Ok(()),
                        }
                    });
                }
                assert_eq!(
                    command.status().unwrap_err().kind(),
                    io::ErrorKind::NotFound
                );
            });
            (&release.0).read_exact(&mut [0]).unwrap();
            operation()
        })
    }

    #[test]
    fn pre_exec_child_exits_after_its_parent_exits() {
        const CHILD_ROOT: &str = "ASTROFARER_TEST_SPAWN_PARENT_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            during_spawn(Path::new(&root), || {
                println!("child reached pre-exec");
                // Exit without running the socket shutdown guard.
                std::process::exit(0);
            });
            unreachable!();
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "operation::tree_checkpoint::tests::pre_exec_child_exits_after_its_parent_exits",
                "--nocapture",
            ])
            .env(CHILD_ROOT, tmp.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(parent.wait().unwrap().success());
        let mut stdout = parent.stdout.take().unwrap();
        // The pre-exec child inherits stdout, so a hangup shows that it has closed it.
        let mut pipe = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        // SAFETY: poll gets one initialized descriptor with stdout kept open.
        let ready = unsafe { libc::poll(&mut pipe, 1, PRE_EXEC_TIMEOUT_MS + 2_000) };
        assert_eq!(ready, 1, "the pre-exec child kept the output pipe open");
        assert_ne!(pipe.revents & libc::POLLHUP, 0);
        let mut output = String::new();
        stdout.read_to_string(&mut output).unwrap();
        assert!(output.contains("child reached pre-exec"));
    }

    #[test]
    fn stopped_copies_are_reopenable_listed_and_discardable_during_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [source, destination, store] = ["source", "destination", "state"].map(|n| root.join(n));
        fs::write(&source, b"source").unwrap();
        let items = [(source.clone(), destination.clone())];
        let controller = Controller::default();

        for _ in 0..4 {
            let tree = TreeRecord::create(&store, &items, false).unwrap();
            let path = tree.path.clone();
            let tree = during_spawn(root, || {
                drop(tree);
                TreeRecord::open(&path).expect("reopen a stopped tree copy")
            });
            during_spawn(root, || {
                drop(tree);
                let found = all(&store);
                assert_eq!(found.len(), 1);
                assert_eq!(found[0].path, path);
                assert!(!found[0].running);
                let listed = interrupted(&store);
                assert_eq!(listed.len(), 1, "list a stopped tree copy");
                assert_eq!(listed[0].record, path);
            });
            let tree = TreeRecord::open(&path).unwrap();
            during_spawn(root, || {
                drop(tree);
                assert_eq!(discard(&path).expect("discard a stopped tree copy"), None);
            });
            assert!(!path.exists());
            assert_eq!(discard(&path).unwrap(), None);

            let (copy, partial) = Checkpoint::create(&store, &source, &destination, false).unwrap();
            let copy = Checkpoint::load(copy.record()).unwrap();
            let partial = during_spawn(root, || {
                drop(partial);
                let (partial, offset) = copy
                    .resume(&controller)
                    .expect("reopen a stopped file copy");
                assert_eq!(offset, 0);
                partial
            });
            during_spawn(root, || {
                drop(partial);
                let listed = interrupted(&store);
                assert_eq!(listed.len(), 1, "list a stopped file copy");
                assert_eq!(listed[0].record, copy.record());
            });
            let (partial, _) = copy.resume(&controller).unwrap();
            during_spawn(root, || {
                drop(partial);
                assert_eq!(
                    copy.discard_interrupted()
                        .expect("discard a stopped file copy"),
                    None
                );
            });
            assert!(!destination.exists());
            assert!(!copy.record().exists());
            assert!(!copy.partial().exists());
            assert_eq!(copy.discard_interrupted().unwrap(), None);
            assert_eq!(fs::read(&source).unwrap(), b"source");
            assert!(interrupted(&store).is_empty());
        }
    }

    const LOCK_CHILD_ROOT: &str = "ASTROFARER_TEST_CHECKPOINT_LOCK_CHILD_ROOT";

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn checkpoint_lock_child() {
        let Some(root) = std::env::var_os(LOCK_CHILD_ROOT).map(PathBuf::from) else {
            return;
        };
        let tree = all(&root.join("tree-state")).pop().unwrap();
        let tree = TreeRecord::open(&tree.path).unwrap();
        let copy = copy_checkpoint::saved(&root.join("file-state"))
            .pop()
            .unwrap();
        let (partial, _) = copy.resume(&Controller::default()).unwrap();
        fs::write(root.join("locked"), b"").unwrap();
        // Stay locked until killed, or until the parent closes the pipe.
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
        drop((tree, partial));
    }

    #[test]
    fn live_copies_remain_locked_and_hidden_during_spawn() {
        struct Holder(Child);

        impl Drop for Holder {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [source, destination, tree_store, file_store] =
            ["source", "destination", "tree-state", "file-state"].map(|n| root.join(n));
        fs::write(&source, b"source").unwrap();
        let tree = TreeRecord::create(&tree_store, &[(source.clone(), destination.clone())], false)
            .unwrap();
        let tree_path = tree.path.clone();
        let (copy, partial) =
            Checkpoint::create(&file_store, &source, &destination, false).unwrap();
        let assert_running = || {
            let blocked = io::ErrorKind::WouldBlock;
            assert_eq!(
                during_spawn(root, || TreeRecord::open(&tree_path))
                    .unwrap_err()
                    .kind(),
                blocked
            );
            assert_eq!(
                during_spawn(root, || discard(&tree_path))
                    .unwrap_err()
                    .kind(),
                blocked
            );
            let found = during_spawn(root, || all(&tree_store));
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].path, tree_path);
            assert!(found[0].running);
            assert!(during_spawn(root, || interrupted(&tree_store)).is_empty());
            assert_eq!(
                during_spawn(root, || copy.resume(&Controller::default()))
                    .unwrap_err()
                    .kind(),
                blocked
            );
            assert_eq!(
                during_spawn(root, || copy.discard_interrupted())
                    .unwrap_err()
                    .kind(),
                blocked
            );
            assert!(during_spawn(root, || interrupted(&file_store)).is_empty());
            assert!(copy.record().exists());
            assert_eq!(fs::read(&destination).unwrap(), b"");
        };
        // A background save or publish can still own the partial file.
        let partial = std::sync::Arc::new(partial);
        let background = std::sync::Arc::clone(&partial);
        drop(partial);
        assert_running();
        drop((tree, background));

        let mut holder = Holder(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "operation::tree_checkpoint::tests::checkpoint_lock_child",
                ])
                .env(LOCK_CHILD_ROOT, root)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        while !root.join("locked").exists() {
            assert!(holder.0.try_wait().unwrap().is_none(), "lock holder exited");
            assert!(start.elapsed() < Duration::from_secs(10), "no locks taken");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_running();
        drop(holder);
        assert_eq!(interrupted(&tree_store)[0].record, tree_path);
        assert_eq!(interrupted(&file_store)[0].record, copy.record());
        assert_eq!(discard(&tree_path).unwrap(), None);
        assert_eq!(copy.discard_interrupted().unwrap(), None);
    }

    #[test]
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
    fn a_name_taken_by_another_job_is_neither_copied_nor_claimed() {
        let tmp = tempfile::tempdir().unwrap();
        let [from, to, store] = ["from", "to", "state"].map(|n| tmp.path().join(n));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let (source, copy) = (from.join("big"), to.join("big"));
        fs::write(&source, vec![7; 4096]).unwrap();
        // The job that won the name was interrupted with its partial copy saved
        let (winner, lock) = Checkpoint::create(&store, &source, &copy, false).unwrap();
        drop(lock);

        let mut record = TreeRecord::create(&store, &[(from.clone(), to.clone())], false).unwrap();
        let path = record.path.clone();
        record.writing(&source, &copy, &copy);
        record.taken(&source, &copy, &copy);
        drop(record);

        let journal = TreeRecord::open(&path).unwrap().journal;
        assert_eq!(journal.copied(), 0);
        assert!(!journal.claims(&source, &copy));
        assert_eq!(discard(&path).unwrap(), None);
        assert!(winner.partial().exists());
        assert_eq!(copy_checkpoint::saved(&store), [winner]);
    }

    #[test]
    fn discarding_leaves_a_file_that_took_a_held_name_and_removes_the_jobs_own() {
        let tmp = tempfile::tempdir().unwrap();
        let [from, to, store] = ["from", "to", "state"].map(|n| tmp.path().join(n));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let mut record = TreeRecord::create(&store, &[(from.clone(), to.clone())], false).unwrap();
        let path = record.path.clone();
        let data = vec![7; 4096];
        let mut partials = Vec::new();
        // Another program's files under held names, also one whose checkpoint went with a
        // cancelled resume, and the job's own partial and cut off files
        for name in [
            "empty",
            "start",
            "same",
            "touched",
            "partial",
            "cut",
            "cancelled",
        ] {
            let (source, copy) = (from.join(name), to.join(name));
            fs::write(&source, &data).unwrap();
            if name == "cut" {
                record.writing(&source, &copy, &copy);
                fs::write(&copy, &data[..100]).unwrap();
                continue;
            }
            record.holding(&source, &copy, &copy);
            if name == "cancelled" {
                fs::write(&copy, &data[..100]).unwrap();
                continue;
            }
            let (mut checkpoint, file) = Checkpoint::create(&store, &source, &copy, false).unwrap();
            file.write_all_at(&data[..100], 0).unwrap();
            checkpoint.confirm(&file, 100).unwrap();
            partials.push(checkpoint.partial().to_path_buf());
            let theirs = to.join("theirs");
            match name {
                "empty" => drop(File::create(&theirs).unwrap()),
                "start" => fs::write(&theirs, &data[..100]).unwrap(),
                "same" => fs::write(&theirs, &data).unwrap(),
                "touched" => File::options()
                    .write(true)
                    .open(&copy)
                    .unwrap()
                    .set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap(),
                _ => {}
            }
            if theirs.exists() {
                fs::rename(&theirs, &copy).unwrap();
            }
        }
        drop(record);

        assert_eq!(discard(&path).unwrap(), None);

        for (name, content) in [
            ("empty", &[][..]),
            ("start", &data[..100]),
            ("same", &data),
            ("touched", &[]),
            ("cancelled", &data[..100]),
        ] {
            assert_eq!(fs::read(to.join(name)).unwrap(), content, "{name}");
        }
        for gone in [to.join("partial"), to.join("cut")].iter().chain(&partials) {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert_eq!(fs::read_dir(&to).unwrap().count(), 5);
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
    }

    #[test]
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
        // Another program's file that took the name first, which happens to start the same
        record.writing(&from.join("late"), &to.join("late"), &to.join("late"));
        fs::write(from.join("late"), "abcd").unwrap();
        fs::write(to.join("late"), "").unwrap();
        record.taken(&from.join("late"), &to.join("late"), &to.join("late"));

        assert_eq!(
            discard(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(record);
        assert_eq!(discard(&path).unwrap(), None);

        assert!(!to.join("cut").exists());
        for (name, content) in [
            ("whole", "abcd"),
            ("theirs", "xy"),
            ("done", "ab"),
            ("late", ""),
        ] {
            assert_eq!(fs::read_to_string(to.join(name)).unwrap(), content);
        }
        assert_eq!(fs::read_dir(&from).unwrap().count(), 5);
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        assert_eq!(discard(&path).unwrap(), None);
    }
}
