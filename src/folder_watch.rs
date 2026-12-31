//! Watching the shown folders for changes. A drive is asked to add a watch, so a thread of its own
//! does that.

use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{Debouncer, RecommendedCache};
use rustc_hash::FxHashSet;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::watch;

/// How long a scan waits for the watch of its folder, in case the thread is held by another one.
const PATIENCE: Duration = Duration::from_secs(1);

type Watcher = Debouncer<RecommendedWatcher, RecommendedCache>;

pub(crate) struct FolderWatch {
    requests: mpsc::Sender<(u64, FxHashSet<PathBuf>)>,
    wanted: FxHashSet<PathBuf>,
    /// Number of the last request
    sent: u64,
    /// Number of the last request that was carried out
    done: watch::Receiver<u64>,
}

impl FolderWatch {
    pub(crate) fn new(mut watcher: Watcher) -> Self {
        let (requests, received) = mpsc::channel::<(u64, FxHashSet<PathBuf>)>();
        let (done_tx, done) = watch::channel(0);
        std::thread::spawn(move || {
            let mut watched = FxHashSet::default();
            while let Ok(request) = received.recv() {
                let (number, wanted) = received.try_iter().last().unwrap_or(request);
                replace_watches(&mut watcher, &watched, &wanted);
                watched = wanted;
                done_tx.send_replace(number);
            }
        });
        Self {
            requests,
            wanted: FxHashSet::default(),
            sent: 0,
            done,
        }
    }

    /// Watches `folders` and no others from soon on.
    pub(crate) fn watch(&mut self, folders: FxHashSet<PathBuf>) {
        if folders == self.wanted {
            return;
        }
        self.wanted.clone_from(&folders);
        self.sent += 1;
        if self.requests.send((self.sent, folders)).is_err() {
            log::warn!("the thread that watches folders has ended");
        }
    }

    /// Waits until the folders asked for are watched, so that a scan started after it misses no
    /// change.
    pub(crate) fn ready(&self) -> impl Future<Output = ()> + Send + use<> {
        let (sent, mut done) = (self.sent, self.done.clone());
        async move {
            let watched = done.wait_for(|done| *done >= sent);
            if tokio::time::timeout(PATIENCE, watched).await.is_err() {
                log::warn!("listing a folder before it is watched");
            }
        }
    }
}

fn replace_watches(watcher: &mut Watcher, old: &FxHashSet<PathBuf>, new: &FxHashSet<PathBuf>) {
    for path in old.difference(new) {
        match watcher.unwatch(path) {
            Ok(()) => log::debug!("unwatching {}", path.display()),
            Err(err) => log::debug!("failed to unwatch {}: {}", path.display(), err),
        }
    }
    for path in new.difference(old) {
        match watcher.watch(path, RecursiveMode::NonRecursive) {
            Ok(()) => log::debug!("watching {}", path.display()),
            Err(err) => log::debug!("failed to watch {}: {}", path.display(), err),
        }
    }
}
