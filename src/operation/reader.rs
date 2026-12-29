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

/// Slows down or holds chosen operations at every [`checkpoint`], so that a test can cancel one
/// while it is at work on little data.
#[cfg(test)]
pub(crate) mod throttle {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::Controller;

    #[derive(Clone)]
    struct Slowed {
        dir: PathBuf,
        delay: Duration,
        passed: Arc<AtomicUsize>,
        /// Bytes at which an operation is held.
        held_at: Arc<AtomicU64>,
    }

    static SLOWED: Mutex<Vec<Slowed>> = Mutex::new(Vec::new());

    /// Slows or holds operations whose current path is inside a folder, until dropped.
    pub(crate) struct Throttle(Slowed);

    impl Throttle {
        /// Makes every checkpoint of an operation working inside `dir` take `delay`.
        pub(crate) fn new(dir: &Path, delay: Duration) -> Self {
            Self::register(dir, delay, u64::MAX)
        }

        /// Holds an operation working inside `dir` at the first checkpoint where it has done
        /// `bytes` of its work, until it is cancelled. However slow the machine is, it is still
        /// at work when the test looks.
        pub(crate) fn holding(dir: &Path, bytes: u64) -> Self {
            Self::register(dir, Duration::ZERO, bytes)
        }

        fn register(dir: &Path, delay: Duration, held_at: u64) -> Self {
            let entry = Slowed {
                dir: dir.to_path_buf(),
                delay,
                passed: Arc::default(),
                held_at: Arc::new(AtomicU64::new(held_at)),
            };
            slowed().push(entry.clone());
            Self(entry)
        }

        /// Lets a held operation go on until it has done `bytes` of its work.
        pub(crate) fn hold_at(&self, bytes: u64) {
            self.0.held_at.store(bytes, Ordering::SeqCst);
        }

        /// How many checkpoints were reached so far.
        pub(crate) fn checkpoints(&self) -> Arc<AtomicUsize> {
            self.0.passed.clone()
        }
    }

    impl Drop for Throttle {
        fn drop(&mut self) {
            self.hold_at(u64::MAX);
            slowed().retain(|entry| entry.dir != self.0.dir);
        }
    }

    fn slowed() -> std::sync::MutexGuard<'static, Vec<Slowed>> {
        SLOWED.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(controller: &Controller) -> Option<Slowed> {
        let path = controller.snapshot().current_path?;
        slowed()
            .iter()
            .find(|entry| path.starts_with(&entry.dir))
            .cloned()
    }

    /// Bytes an operation has written, and those it has compared of the current file.
    fn work_done(controller: &Controller) -> u64 {
        let snapshot = controller.snapshot();
        snapshot.bytes_done
            + snapshot
                .verifying
                .map_or(0, |verifying| verifying.bytes_done)
    }

    pub(super) fn wait(controller: &Controller) {
        let Some(entry) = find(controller) else {
            return;
        };
        std::thread::sleep(entry.delay);
        entry.passed.fetch_add(1, Ordering::SeqCst);
        while work_done(controller) >= entry.held_at.load(Ordering::SeqCst)
            && !controller.is_cancelled()
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// [`wait`] for asynchronous work, which leaves its thread to the other operations.
    pub(crate) async fn wait_async(controller: &Controller) {
        if find(controller).is_some() {
            let controller = controller.clone();
            _ = compio::runtime::spawn_blocking(move || wait(&controller)).await;
        }
    }
}
