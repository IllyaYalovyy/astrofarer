//! The destination side of compression and extraction.
//!
//! It can be on mounted storage that goes away part way. A failure there names the stage and the
//! place, and temporary data that cannot be removed is named too. Sources are only ever read, and
//! nothing appears under the final name before it is complete, so the operation can be run again.

use std::cell::OnceCell;
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;

use super::{Controller, OperationError, OperationErrorType};
use crate::fl;

#[cfg(test)]
pub(crate) use self::fault::{connected, reach};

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
pub(crate) fn left_behind(error: OperationError, path: &Path) -> OperationError {
    let note = fl!("temporary-left-behind", path = path.display().to_string());
    OperationError {
        kind: OperationErrorType::LeftBehind(format!("{error}\n{note}")),
    }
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

/// Simulates storage that is disconnected while an operation uses it.
#[cfg(test)]
pub(crate) mod fault {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::Stage;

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
