use std::path::Path;
use std::{fs, io};

use cosmic::iced::futures;

use crate::operation::OperationError;

use super::Controller;

/// Waits while the operation is paused, and fails once it is cancelled or has failed.
///
/// For blocking threads. Archive work calls this between pieces of bounded size, so that a
/// cancellation does not have to wait for a whole folder or a large file.
pub(crate) fn checkpoint(controller: &Controller) -> Result<(), OperationError> {
    #[cfg(test)]
    throttle::wait(controller);
    futures::executor::block_on(controller.check())
        .map_err(|state| OperationError::from_state(state, controller))
}

/// A reader or writer with a [`checkpoint`] before every read and write, for the loops inside
/// archive libraries.
pub(crate) struct Controlled<T> {
    inner: T,
    controller: Controller,
}

impl<T> Controlled<T> {
    pub(crate) fn new(inner: T, controller: Controller) -> Self {
        Self { inner, controller }
    }

    pub(crate) fn into_inner(self) -> T {
        self.inner
    }

    fn checkpoint(&self) -> io::Result<()> {
        // Not `ErrorKind::Interrupted`, which would be retried
        checkpoint(&self.controller).map_err(io::Error::other)
    }
}

impl<T: io::Read> io::Read for Controlled<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.checkpoint()?;
        self.inner.read(buf)
    }
}

impl<T: io::Write> io::Write for Controlled<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.checkpoint()?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: io::Seek> io::Seek for Controlled<T> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

// Special reader just for operations, handling cancel and progress
pub struct OpReader {
    file: Controlled<fs::File>,
    metadata: fs::Metadata,
    current: u64,
    controller: Controller,
}

impl OpReader {
    pub fn new<P: AsRef<Path>>(path: P, controller: Controller) -> io::Result<Self> {
        let file = fs::File::open(&path)?;
        let metadata = file.metadata()?;
        Ok(Self {
            file: Controlled::new(file, controller.clone()),
            metadata,
            current: 0,
            controller,
        })
    }
}

impl io::Read for OpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(buf)?;
        self.current += count as u64;

        let progress = self.current as f32 / self.metadata.len() as f32;
        self.controller.set_progress(progress);
        // The archive does not say how many files or bytes it holds once unpacked, so these
        // count the bytes of the archive itself.
        let total = self.metadata.len();
        self.controller.update_snapshot(|snapshot| {
            snapshot.bytes_done = self.current.min(total);
            snapshot.total_bytes = Some(total);
        });

        Ok(count)
    }
}

/// Slows down chosen operations at every [`checkpoint`], so that a test can cancel one while it
/// is at work on little data.
#[cfg(test)]
pub(crate) mod throttle {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::Controller;

    type Slowed = (PathBuf, Duration, Arc<AtomicUsize>);

    static SLOWED: Mutex<Vec<Slowed>> = Mutex::new(Vec::new());

    /// Slows operations whose current path is inside a folder, until dropped.
    pub(crate) struct Throttle {
        dir: PathBuf,
        passed: Arc<AtomicUsize>,
    }

    impl Throttle {
        /// Makes every checkpoint of an operation working inside `dir` take `delay`.
        pub(crate) fn new(dir: &Path, delay: Duration) -> Self {
            let passed = Arc::new(AtomicUsize::new(0));
            slowed().push((dir.to_path_buf(), delay, passed.clone()));
            Self {
                dir: dir.to_path_buf(),
                passed,
            }
        }

        /// How many checkpoints were reached so far.
        pub(crate) fn checkpoints(&self) -> Arc<AtomicUsize> {
            self.passed.clone()
        }
    }

    impl Drop for Throttle {
        fn drop(&mut self) {
            slowed().retain(|(dir, ..)| *dir != self.dir);
        }
    }

    fn slowed() -> std::sync::MutexGuard<'static, Vec<Slowed>> {
        SLOWED.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn wait(controller: &Controller) {
        let Some(path) = controller.snapshot().current_path else {
            return;
        };
        let found = slowed()
            .iter()
            .find(|(dir, ..)| path.starts_with(dir))
            .map(|(_, delay, passed)| (*delay, passed.clone()));
        if let Some((delay, passed)) = found {
            std::thread::sleep(delay);
            passed.fetch_add(1, Ordering::SeqCst);
        }
    }
}
