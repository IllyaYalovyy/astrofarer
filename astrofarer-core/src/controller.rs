use crate::progress::ProgressSnapshot;
use crate::runtime::sync::Notify;
use crate::sync::atomic::{self, AtomicU16};
use crate::sync::{Arc, Mutex, PoisonError};
use atomic_float::AtomicF32;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
#[repr(u16)]
pub enum ControllerState {
    Cancelled,
    Failed,
    Paused,
    Running,
}

#[derive(Debug)]
struct ControllerInner {
    state: AtomicU16,
    progress: AtomicF32,
    snapshot: Mutex<ProgressSnapshot>,
    notify: Notify,
}

#[derive(Debug)]
pub struct Controller {
    primary: bool,
    inner: Arc<ControllerInner>,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            primary: true,
            inner: Arc::new(ControllerInner {
                state: AtomicU16::new(ControllerState::Running.into()),
                progress: AtomicF32::new(0.0),
                snapshot: Mutex::new(ProgressSnapshot::default()),
                notify: Notify::new(),
            }),
        }
    }
}

impl Controller {
    pub async fn check(&self) -> Result<(), ControllerState> {
        loop {
            let notified = self.inner.notify.notified();
            match self.state() {
                ControllerState::Cancelled => return Err(ControllerState::Cancelled),
                ControllerState::Failed => return Err(ControllerState::Failed),
                ControllerState::Paused => (),
                ControllerState::Running => return Ok(()),
            }

            notified.await;
        }
    }

    pub fn progress(&self) -> f32 {
        self.inner.progress.load(atomic::Ordering::Relaxed)
    }

    pub fn set_progress(&self, progress: f32) {
        self.inner
            .progress
            .swap(progress, atomic::Ordering::Relaxed);
    }

    /// Bytes and files done and left, as last reported by the operation.
    pub fn snapshot(&self) -> ProgressSnapshot {
        self.inner
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replace the reported counts. This leaves the fraction from [`Self::progress`] alone.
    pub fn set_snapshot(&self, snapshot: ProgressSnapshot) {
        self.update_snapshot(|current| *current = snapshot);
    }

    /// Change the reported counts in place. This leaves the fraction alone.
    pub fn update_snapshot(&self, update: impl FnOnce(&mut ProgressSnapshot)) {
        update(
            &mut self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    /// Report an operation that counts files but cannot know bytes.
    pub fn set_files(&self, files_done: u64, total_files: u64, current_path: Option<PathBuf>) {
        self.set_snapshot(ProgressSnapshot {
            bytes_done: 0,
            total_bytes: None,
            files_done,
            total_files: Some(total_files),
            current_path,
        });
    }

    pub fn state(&self) -> ControllerState {
        ControllerState::try_from(self.inner.state.load(atomic::Ordering::Relaxed))
            .unwrap_or(ControllerState::Failed)
    }

    pub fn set_state(&self, state: ControllerState) {
        // A pause or resume racing with cancellation must not revive the operation.
        // Keep fetch_update for the crate's Rust 1.95 minimum.
        #[allow(deprecated)]
        if self
            .inner
            .state
            .fetch_update(
                atomic::Ordering::Relaxed,
                atomic::Ordering::Relaxed,
                |current| match ControllerState::try_from(current) {
                    Ok(ControllerState::Running | ControllerState::Paused) => Some(state.into()),
                    _ => None,
                },
            )
            .is_ok()
        {
            self.inner.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self.state(), ControllerState::Cancelled)
    }

    pub fn cancel(&self) {
        self.set_state(ControllerState::Cancelled);
    }

    pub fn is_failed(&self) -> bool {
        matches!(self.state(), ControllerState::Failed)
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.state(), ControllerState::Paused)
    }

    pub fn pause(&self) {
        self.set_state(ControllerState::Paused);
    }

    /// Returns when the state is paused.
    ///
    /// Use this to pause futures.
    pub async fn until_paused(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if matches!(self.state(), ControllerState::Paused) {
                return;
            }

            notified.await;
        }
    }

    /// Returns when the operation resumes or terminates.
    ///
    /// Use this to resume futures.
    pub async fn until_unpaused(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if self.state() != ControllerState::Paused {
                return;
            }

            notified.await;
        }
    }

    pub fn unpause(&self) {
        self.set_state(ControllerState::Running);
    }
}

impl Clone for Controller {
    fn clone(&self) -> Self {
        Self {
            primary: false,
            inner: self.inner.clone(),
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Cancel operations if primary controller is dropped and controller is still running
        if self.primary && self.state() != ControllerState::Failed {
            self.cancel();
        }
    }
}
