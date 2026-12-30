//! The destination side of compression, extraction, copies and moves.
//!
//! It can be on mounted storage that goes away part way. A failure there names the stage and the
//! place, and temporary data that cannot be removed is named too. Sources are only ever read, and
//! nothing appears under the final name before it is complete, so the operation can be run again.
//!
//! A move removes sources, so it also has to tell a refusal from an answer that never came: see
//! [`unanswered`].

#[cfg(target_os = "linux")]
use rustix::fs::{CWD, RenameFlags};
use std::cell::OnceCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::{Controller, OperationError, OperationErrorType};
use crate::fl;

#[cfg(test)]
pub(crate) use self::fault::{acknowledge, connected, reach};

/// Give saved work its final name, keeping it at `from` if that name is taken.
pub(super) fn publish_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    let mut staged = tempfile::TempPath::try_from_path(from)?;
    staged.disable_cleanup(true);
    staged.persist_noclobber(to).map_err(|err| err.error)
}

/// Rename `from` to `to`, failing with `AlreadyExists` if anything has that name. Fails with
/// `Unsupported` where the system or the filesystem cannot promise that.
#[cfg(target_os = "linux")]
pub(super) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::check_rename_new(from)?;
    rename_with(from, to, RenameFlags::NOREPLACE)
}

/// Swap the files at `a` and `b` in one step, failing with `NotFound` if either is missing. Fails
/// with `Unsupported` where the system or the filesystem cannot do that.
#[cfg(target_os = "linux")]
pub(super) fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    rename_with(a, b, RenameFlags::EXCHANGE)
}

/// Flush everything pending on the filesystem that holds `file` to storage. Since Linux 5.8 this
/// also fails if a write to any file there failed since `file` was opened.
#[cfg(target_os = "linux")]
pub(crate) fn sync_filesystem(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    // SAFETY: the descriptor stays open for the duration of the call
    if unsafe { libc::syncfs(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn rename_new(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn exchange(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
fn rename_with(from: &Path, to: &Path, flags: RenameFlags) -> io::Result<()> {
    use rustix::io::Errno;

    rustix::fs::renameat_with(CWD, from, CWD, to, flags).map_err(|errno| match errno {
        Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP => io::ErrorKind::Unsupported.into(),
        errno => errno.into(),
    })
}

/// Make a named pipe at `path` for its owner alone.
pub(crate) fn make_pipe(path: &Path) -> io::Result<()> {
    use rustix::fs::Mode;

    #[cfg(test)]
    fault::check_pipe(path)?;
    Ok(rustix::fs::mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR)?)
}

/// Remove the file at `path` if `ours` tells that it is the one the operation made, without
/// removing another program's file that takes the name meanwhile. What is there is first renamed
/// to a hidden name that nothing else uses and looked at there; another file gets its name back.
///
/// Fails with where something may be left: the file that could not be removed or given back,
/// or `path` itself where the filesystem cannot rename without replacing.
pub(crate) fn remove_own(path: &Path, ours: impl Fn(&fs::Metadata) -> bool) -> Result<(), PathBuf> {
    // What is not even ours before is not set aside
    match fs::symlink_metadata(path) {
        Ok(there) if ours(&there) => {}
        Ok(_) => return Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            log::warn!("failed to look at {}: {err}", path.display());
            return Err(path.to_path_buf());
        }
    }
    let aside = hidden_path(path);
    match rename_new(path, &aside) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            log::warn!("failed to set {} aside to remove it: {err}", path.display());
            return Err(path.to_path_buf());
        }
    }
    let removed = match fs::symlink_metadata(&aside) {
        Ok(there) if ours(&there) => fs::remove_file(&aside),
        _ => rename_new(&aside, path),
    };
    removed.map_err(|err| {
        log::warn!("failed to remove or restore {}: {err}", aside.display());
        aside
    })
}

/// A random hidden name beside `path`.
fn hidden_path(path: &Path) -> PathBuf {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    path.with_file_name(format!(".astrofarer-{random:016x}.tmp"))
}

/// What was being done at the destination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stage {
    /// Creating the temporary file or folder
    Create,
    Write,
    /// Flushing to storage, where mounted storage often reports failed writes
    Save,
    /// Giving the finished result its name
    Publish,
}

impl Stage {
    /// The failure of an operation at this stage, while working on `destination`.
    pub(crate) fn error(
        self,
        destination: &Path,
        cause: &io::Error,
        controller: &Controller,
    ) -> OperationError {
        let path = destination.display().to_string();
        let error = cause.to_string();
        let message = match self {
            Self::Create => fl!("destination-create-failed", path = path, error = error),
            Self::Write => fl!("destination-write-failed", path = path, error = error),
            Self::Save => fl!("destination-save-failed", path = path, error = error),
            Self::Publish => fl!("destination-publish-failed", path = path, error = error),
        };
        OperationError::from_err(message, controller)
    }
}

/// `error`, also telling that temporary data may remain at `path`.
pub(crate) fn left_behind(mut error: OperationError, path: &Path) -> OperationError {
    let extra = fl!("temporary-left-behind", path = path.display().to_string());
    if let OperationErrorType::LeftBehind { note, .. } = &mut error.kind {
        note.push('\n');
        note.push_str(&extra);
    } else {
        error.kind = OperationErrorType::LeftBehind {
            cause: error.to_string(),
            note: extra,
        };
    }
    error
}

/// `error` of an operation that then tried to remove its temporary data at `path`.
pub(crate) fn discarded(
    error: OperationError,
    path: &Path,
    removed: io::Result<()>,
) -> OperationError {
    match removed {
        Ok(()) => error,
        Err(err) => {
            log::warn!("failed to remove {}: {err}", path.display());
            left_behind(error, path)
        }
    }
}

/// Whether `error` leaves open if mounted storage did what it was asked: the answer was lost, or
/// the storage could not tell. A refusal, such as a full or read-only drive, is not one.
pub(crate) fn unanswered(error: &io::Error) -> bool {
    use io::ErrorKind;

    #[cfg(target_os = "linux")]
    if matches!(
        error.raw_os_error(),
        Some(
            libc::EIO
                | libc::EREMOTEIO
                | libc::ECOMM
                | libc::ENOLINK
                | libc::EHOSTDOWN
                | libc::ENETRESET
                | libc::ESHUTDOWN
        )
    ) {
        return true;
    }
    matches!(
        error.kind(),
        ErrorKind::TimedOut
            | ErrorKind::NotConnected
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::StaleNetworkFileHandle
    )
}

/// The failure of a move that cannot know whether `destination` is complete.
pub(crate) fn unconfirmed(
    destination: &Path,
    cause: &str,
    source: Option<&Path>,
    last_completed: Option<(&Path, &Path)>,
    controller: &Controller,
) -> OperationError {
    let path = destination.display().to_string();
    let mut message = fl!("move-unconfirmed", path = path, error = cause);
    if let Some(path) = source {
        message.push('\n');
        message.push_str(&fl!(
            "move-unconfirmed-source",
            path = path.display().to_string()
        ));
    }
    if let Some((from, to)) = last_completed {
        message.push('\n');
        message.push_str(&fl!(
            "move-unconfirmed-partial",
            from = from.display().to_string(),
            to = to.display().to_string()
        ));
    }
    message.push_str("\n\n");
    message.push_str(&fl!("move-unconfirmed-retry"));
    OperationError::from_kind(OperationErrorType::Unconfirmed(message), controller)
}

/// The first error of a [`Recorded`] file.
#[derive(Clone, Default)]
pub(crate) struct FirstError(Rc<OnceCell<io::Error>>);

impl FirstError {
    pub(crate) fn get(&self) -> Option<&io::Error> {
        self.0.get()
    }

    fn watch<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if let Err(err) = &result
            && err.kind() != io::ErrorKind::Interrupted
        {
            self.0.get_or_init(|| match err.raw_os_error() {
                Some(code) => io::Error::from_raw_os_error(code),
                None => io::Error::new(err.kind(), err.to_string()),
            });
        }
        result
    }
}

/// A file that remembers whether it failed. Archive libraries read one file and write another in
/// one call and pass on errors of either; this tells them apart.
pub(crate) struct Recorded<T> {
    inner: T,
    error: FirstError,
}

impl<T> Recorded<T> {
    pub(crate) fn new(inner: T, error: FirstError) -> Self {
        Self { inner, error }
    }

    pub(crate) fn get_ref(&self) -> &T {
        &self.inner
    }
}

impl<T: io::Read> io::Read for Recorded<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.error.watch(self.inner.read(buf))
    }
}

impl<T: io::Write> io::Write for Recorded<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.error.watch(self.inner.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.error.watch(self.inner.flush())
    }
}

impl<T: io::Seek> io::Seek for Recorded<T> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.error.watch(self.inner.seek(pos))
    }
}

/// The open temporary file of an archive being written.
pub(crate) struct StagedFile {
    file: fs::File,
    #[cfg(test)]
    path: std::path::PathBuf,
}

impl StagedFile {
    pub(crate) fn open(staging: &tempfile::NamedTempFile) -> io::Result<Self> {
        Ok(Self {
            file: staging.as_file().try_clone()?,
            #[cfg(test)]
            path: staging.path().to_path_buf(),
        })
    }

    pub(crate) fn sync(&self) -> io::Result<()> {
        #[cfg(test)]
        reach(Stage::Save, &self.path)?;
        self.file.sync_all()
    }
}

impl io::Write for StagedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(test)]
        reach(Stage::Write, &self.path)?;
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl io::Seek for StagedFile {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Called before `stage` touches `path`. Only tests make it fail.
#[cfg(not(test))]
pub(crate) fn reach(_stage: Stage, _path: &Path) -> io::Result<()> {
    Ok(())
}

/// Called before removing `path`. Only tests make it fail.
#[cfg(not(test))]
pub(crate) fn connected(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Called with the answer of `stage` about `path`. Only tests lose it.
#[cfg(not(test))]
pub(crate) fn acknowledge<T>(_stage: Stage, _path: &Path, answer: io::Result<T>) -> io::Result<T> {
    answer
}

/// Simulates storage that is disconnected while an operation uses it.
#[cfg(test)]
pub(crate) mod fault {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use rustix::io::Errno;

    use super::Stage;

    static UNSUPPORTED_RENAMES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Refuse atomic no-replace renames under a disposable folder.
    pub(crate) struct UnsupportedRename(PathBuf);

    impl UnsupportedRename {
        pub(crate) fn in_folder(dir: &Path) -> Self {
            UNSUPPORTED_RENAMES.lock().unwrap().push(dir.to_path_buf());
            Self(dir.to_path_buf())
        }
    }

    impl Drop for UnsupportedRename {
        fn drop(&mut self) {
            UNSUPPORTED_RENAMES
                .lock()
                .unwrap()
                .retain(|dir| *dir != self.0);
        }
    }

    pub(super) fn check_rename_new(path: &Path) -> io::Result<()> {
        if UNSUPPORTED_RENAMES
            .lock()
            .unwrap()
            .iter()
            .any(|dir| path.starts_with(dir))
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(())
    }

    static REFUSED_PIPES: Mutex<Vec<(PathBuf, Errno)>> = Mutex::new(Vec::new());

    /// Refuses named pipes under a disposable folder with the error of some filesystem.
    pub(crate) struct RefusedPipe(PathBuf);

    impl RefusedPipe {
        pub(crate) fn in_folder(dir: &Path, error: Errno) -> Self {
            REFUSED_PIPES
                .lock()
                .unwrap()
                .push((dir.to_path_buf(), error));
            Self(dir.to_path_buf())
        }
    }

    impl Drop for RefusedPipe {
        fn drop(&mut self) {
            REFUSED_PIPES
                .lock()
                .unwrap()
                .retain(|(dir, _)| *dir != self.0);
        }
    }

    pub(super) fn check_pipe(path: &Path) -> Result<(), Errno> {
        match REFUSED_PIPES
            .lock()
            .unwrap()
            .iter()
            .find(|(dir, _)| path.starts_with(dir))
        {
            Some((_, error)) => Err(*error),
            None => Ok(()),
        }
    }

    /// A folder, the stage that finds it gone, and whether that has happened.
    type Fault = (PathBuf, Stage, bool);

    static FAULTS: Mutex<Vec<Fault>> = Mutex::new(Vec::new());

    fn faults() -> MutexGuard<'static, Vec<Fault>> {
        FAULTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lost() -> io::Error {
        io::Error::from_raw_os_error(libc::ENOTCONN)
    }

    /// Disconnects everything inside a folder once an operation reaches a stage there. From then
    /// on creating, writing, saving, renaming and removing fail, until this is dropped.
    pub(crate) struct Disconnect(PathBuf);

    impl Disconnect {
        pub(crate) fn at(stage: Stage, dir: &Path) -> Self {
            faults().push((dir.to_path_buf(), stage, false));
            Self(dir.to_path_buf())
        }

        /// Whether any operation has run into the disconnection.
        pub(crate) fn happened(&self) -> bool {
            faults()
                .iter()
                .any(|(dir, _, gone)| *dir == self.0 && *gone)
        }
    }

    impl Drop for Disconnect {
        fn drop(&mut self) {
            faults().retain(|(dir, ..)| *dir != self.0);
        }
    }

    pub(crate) fn reach(stage: Stage, path: &Path) -> io::Result<()> {
        for (dir, at, gone) in faults().iter_mut() {
            if path.starts_with(dir) && (*gone || *at == stage) {
                *gone = true;
                return Err(lost());
            }
        }
        Ok(())
    }

    static LOST_ACKS: Mutex<Vec<(PathBuf, Stage)>> = Mutex::new(Vec::new());

    fn lost_acks() -> MutexGuard<'static, Vec<(PathBuf, Stage)>> {
        LOST_ACKS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loses the answer of a stage inside a folder: the work is done there, but the operation is
    /// told that it timed out. Lasts until this is dropped.
    pub(crate) struct LostAck(PathBuf);

    impl LostAck {
        pub(crate) fn at(stage: Stage, dir: &Path) -> Self {
            lost_acks().push((dir.to_path_buf(), stage));
            Self(dir.to_path_buf())
        }
    }

    impl Drop for LostAck {
        fn drop(&mut self) {
            lost_acks().retain(|(dir, _)| *dir != self.0);
        }
    }

    pub(crate) fn acknowledge<T>(
        stage: Stage,
        path: &Path,
        answer: io::Result<T>,
    ) -> io::Result<T> {
        let lost = lost_acks()
            .iter()
            .any(|(dir, at)| *at == stage && path.starts_with(dir));
        if lost && answer.is_ok() {
            return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
        }
        answer
    }

    pub(crate) fn connected(path: &Path) -> io::Result<()> {
        if faults()
            .iter()
            .any(|(dir, _, gone)| *gone && path.starts_with(dir))
        {
            return Err(lost());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_own_file_is_removed_even_if_another_takes_the_name_meanwhile() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, theirs) = (tmp.path().join("a"), tmp.path().join("theirs"));
        let names = || {
            let mut names: Vec<_> = fs::read_dir(tmp.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };

        // Calls `then` once the file at the name is set aside, after it looked like ours
        fn looked_at<'a>(
            then: &'a dyn Fn(&fs::Metadata) -> bool,
        ) -> impl Fn(&fs::Metadata) -> bool + 'a {
            let calls = std::cell::Cell::new(0);
            move |there| {
                calls.set(calls.get() + 1);
                calls.get() == 1 || then(there)
            }
        }

        // Another program renames its file to the name while this one is looked at
        fs::write(&path, "ours").unwrap();
        fs::write(&theirs, "theirs").unwrap();
        remove_own(
            &path,
            looked_at(&|_| {
                fs::rename(&theirs, &path).unwrap();
                true
            }),
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        assert_eq!(names(), ["a"]);

        // A file that only looked like ours is given its name back
        remove_own(&path, looked_at(&|_| false)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        assert_eq!(names(), ["a"]);

        remove_own(&path, |there| there.len() == 6).unwrap();
        assert!(names().is_empty());
        remove_own(&path, |_| panic!("nothing is there")).unwrap();

        // What cannot be given back is named
        fs::write(&path, "theirs").unwrap();
        let left = remove_own(
            &path,
            looked_at(&|_| {
                fs::write(&path, "newer").unwrap();
                false
            }),
        )
        .unwrap_err();
        assert_eq!(fs::read(&left).unwrap(), b"theirs");
        assert_eq!(fs::read(&path).unwrap(), b"newer");
    }

    #[test]
    fn only_a_lost_or_unknown_answer_is_unanswered() {
        let code = io::Error::from_raw_os_error;
        for lost in [
            libc::ETIMEDOUT,
            libc::ENOTCONN,
            libc::ECONNRESET,
            libc::ECONNABORTED,
            libc::EHOSTUNREACH,
            libc::ESTALE,
            libc::EPIPE,
            libc::EIO,
            libc::EREMOTEIO,
            libc::EHOSTDOWN,
        ] {
            assert!(unanswered(&code(lost)), "{}", code(lost));
        }
        for refused in [
            libc::ENOSPC,
            libc::EDQUOT,
            libc::EACCES,
            libc::EPERM,
            libc::EROFS,
            libc::EEXIST,
            libc::ENOENT,
            libc::EXDEV,
            libc::ENOTSUP,
        ] {
            assert!(!unanswered(&code(refused)), "{}", code(refused));
        }
    }
}
