// SPDX-License-Identifier: GPL-3.0-only

use std::borrow::Borrow;
use std::fs::{File, TryLockError};
use std::io;
use std::ops::Deref;
use std::thread;
use std::time::{Duration, Instant};

const MAX_WAIT: Duration = Duration::from_millis(100);
const RETRY_INTERVAL: Duration = Duration::from_millis(2);

#[cfg(test)]
thread_local! {
    static ON_CONTENTION: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn on_contention(callback: impl FnOnce() + 'static) {
    ON_CONTENTION.with(|hook| {
        hook.replace(Some(Box::new(callback)));
    });
}

/// A flock released when this guard drops, even if a child still has the descriptor open.
#[derive(Debug)]
pub(crate) struct LockedFile<F: Borrow<File> = File>(F);

impl<F: Borrow<File>> LockedFile<F> {
    pub(super) fn acquire(
        file: F,
        try_lock: fn(&File) -> Result<(), TryLockError>,
    ) -> io::Result<Self> {
        wait_for_lock(file.borrow(), try_lock)?;
        Ok(Self(file))
    }
}

impl<F: Borrow<File>> Deref for LockedFile<F> {
    type Target = File;

    fn deref(&self) -> &File {
        self.0.borrow()
    }
}

impl<F: Borrow<File>> Drop for LockedFile<F> {
    fn drop(&mut self) {
        if let Err(err) = self.0.borrow().unlock() {
            log::warn!("failed to release a copy lock: {err}");
        }
    }
}

/// After a process exits without dropping the guard, a child may keep its flock until exec.
fn wait_for_lock(file: &File, try_lock: fn(&File) -> Result<(), TryLockError>) -> io::Result<()> {
    let mut result = try_lock(file);
    if matches!(result, Err(TryLockError::WouldBlock)) {
        #[cfg(test)]
        if let Some(callback) = ON_CONTENTION.with(std::cell::Cell::take) {
            callback();
        }
        let deadline = Instant::now() + MAX_WAIT;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            thread::sleep(RETRY_INTERVAL.min(remaining));
            if Instant::now() >= deadline {
                break;
            }
            result = try_lock(file);
            if !matches!(result, Err(TryLockError::WouldBlock)) {
                break;
            }
        }
    }
    result.map_err(Into::into)
}
