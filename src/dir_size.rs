//! Folder size counting off the async executor.
//!
//! The walk and its `stat` calls run on blocking threads, never on the async
//! executor that drives the UI. The async caller only receives throttled
//! snapshots and forwards them.

use rustc_hash::FxHashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

use crate::item::{DirProgress, FsKind};
use crate::operation::{Controller, ControllerState, OperationError};

/// Most threads that walk one folder. Directory walks are bound by file system
/// latency, so a few threads help a lot and many only add contention.
const MAX_WORKERS: usize = 8;

/// Most folders walked at once, however many are being counted. Together with
/// [`MAX_WORKERS`] this bounds the whole process to
/// `MAX_CONCURRENT_WALKS * MAX_WORKERS` walker threads; further folders wait.
const MAX_CONCURRENT_WALKS: usize = 2;

/// How often a paused worker looks at the controller again.
const PAUSE_POLL: Duration = Duration::from_millis(20);

static WALK_SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_WALKS)));

fn worker_count() -> usize {
    thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(2, MAX_WORKERS)
}

/// Directories below the root that a walk does not enter. The value says whether
/// leaving one out makes the total incomplete.
pub(crate) type Skips = FxHashMap<PathBuf, bool>;

/// How a mounted filesystem contributes to a folder count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MountKind {
    Local,
    /// Network storage, or something that may mount it when looked at.
    Remote,
    /// Kernel and desktop interfaces, which take up no storage.
    Virtual,
}

/// Classifies the filesystem type reported by the mount table.
pub(crate) fn mount_kind(fs_type: &str) -> MountKind {
    match fs_type {
        "proc" | "sysfs" | "devtmpfs" | "devpts" | "cgroup" | "cgroup2" | "securityfs"
        | "debugfs" | "tracefs" | "configfs" | "pstore" | "bpf" | "mqueue" | "hugetlbfs"
        | "fusectl" | "binfmt_misc" | "rpc_pipefs" | "efivarfs" | "selinuxfs" | "nsfs"
        | "fuse.portal" => MountKind::Virtual,
        "autofs" | "9p" | "virtiofs" | "fuse.curlftpfs" | "fuse.smbnetfs" | "fuse.jmtpfs"
        | "fuse.simple-mtpfs" => MountKind::Remote,
        _ if FsKind::from_fs_type(fs_type) == FsKind::Local => MountKind::Local,
        _ => MountKind::Remote,
    }
}

/// Mount points with their filesystem types, in mount order.
///
/// Linux mountinfo escapes four path bytes but otherwise preserves the
/// original filename bytes, including paths that are not UTF-8.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn mount_points(bytes: &[u8]) -> io::Result<Vec<(PathBuf, String)>> {
    use std::os::unix::ffi::OsStringExt;

    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid mountinfo");
    let mut mounts = Vec::new();
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let mut fields = line.split(|&byte| byte == b' ');
        let point = fields.nth(4).ok_or_else(invalid)?;
        fields.find(|&field| field == b"-").ok_or_else(invalid)?;
        let fs_type = fields.next().ok_or_else(invalid)?;

        let mut path = Vec::with_capacity(point.len());
        let mut remaining = point;
        while let Some((&byte, rest)) = remaining.split_first() {
            if byte == b'\\' {
                let decoded = match rest.get(..3) {
                    Some(b"040") => b' ',
                    Some(b"011") => b'\t',
                    Some(b"012") => b'\n',
                    Some(b"134") => b'\\',
                    _ => return Err(invalid()),
                };
                path.push(decoded);
                remaining = &rest[3..];
            } else {
                path.push(byte);
                remaining = rest;
            }
        }
        mounts.push((
            PathBuf::from(std::ffi::OsString::from_vec(path)),
            String::from_utf8_lossy(fs_type).into_owned(),
        ));
    }
    Ok(mounts)
}

/// Mount points in mount order.
#[derive(Debug, Default)]
pub(crate) struct MountTable(pub(crate) Vec<(PathBuf, MountKind)>);

impl MountTable {
    /// The mounts of this moment. Reading them does not touch any of them.
    #[cfg(target_os = "linux")]
    pub(crate) fn current() -> Option<Self> {
        match std::fs::read("/proc/self/mountinfo").and_then(|bytes| Self::from_mountinfo(&bytes)) {
            Ok(mounts) => Some(mounts),
            Err(err) => {
                log::warn!("failed to get mount info: {err}");
                None
            }
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn from_mountinfo(bytes: &[u8]) -> io::Result<Self> {
        let mounts = mount_points(bytes)?;
        Ok(Self(
            mounts
                .into_iter()
                .map(|(path, fs_type)| (path, mount_kind(&fs_type)))
                .collect(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn current() -> Option<Self> {
        Some(Self::default())
    }

    /// Kind of the filesystem holding `path`: that of the innermost mount, and the
    /// latest of several on the same point.
    pub(crate) fn kind_of(&self, path: &Path) -> MountKind {
        self.0
            .iter()
            .filter(|(point, _)| path.starts_with(point))
            .max_by_key(|(point, _)| point.components().count())
            .map_or(MountKind::Local, |&(_, kind)| kind)
    }

    /// Mount points below `root` that a walk must not enter.
    pub(crate) fn skips_below(&self, root: &Path) -> Skips {
        self.0
            .iter()
            .filter(|(point, _)| point != root && point.starts_with(root))
            .filter_map(|(point, _)| match self.kind_of(point) {
                MountKind::Local => None,
                kind => Some((point.clone(), kind == MountKind::Remote)),
            })
            .collect()
    }
}

/// How one walk differs from the default of counting as fast as it can.
#[derive(Clone, Debug)]
pub(crate) struct WalkOptions {
    #[cfg(test)]
    pub mounts: Option<Arc<MountTable>>,
    /// Further limit below [`MAX_WORKERS`].
    pub max_workers: usize,
    /// Pause before each entry, so that tests can keep a small walk running.
    pub throttle: Duration,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            mounts: None,
            max_workers: MAX_WORKERS,
            throttle: Duration::ZERO,
        }
    }
}

/// What a finished walk counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Total {
    pub progress: DirProgress,
    /// Storage below the root was skipped or could not be read.
    pub incomplete: bool,
}

struct Shared {
    options: WalkOptions,
    incomplete: AtomicBool,
    bytes: AtomicU64,
    files: AtomicU64,
    /// Set when the walk is abandoned.
    stop: AtomicBool,
    controller: Controller,
    interval: Duration,
    start: Instant,
    /// Nanoseconds after `start` of the latest snapshot; the lock orders sends.
    last_report: Mutex<u64>,
    last_report_hint: AtomicU64,
}

impl Shared {
    fn snapshot(&self) -> DirProgress {
        // Bytes first: a file is counted before its bytes, so a snapshot rarely
        // shows bytes of files it has not counted.
        let bytes = self.bytes.load(Ordering::Relaxed);
        let files = self.files.load(Ordering::Relaxed);
        DirProgress { bytes, files }
    }

    /// Waits while paused. `false` means the walk should end.
    fn keep_going(&self) -> bool {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return false;
            }
            match self.controller.state() {
                ControllerState::Running => return true,
                ControllerState::Paused => thread::sleep(PAUSE_POLL),
                ControllerState::Cancelled | ControllerState::Failed => return false,
            }
        }
    }

    /// Sends a snapshot if one is due. The common case is a single atomic load.
    fn report(&self, tx: &mpsc::UnboundedSender<DirProgress>) {
        let nanos = |now: Instant| now.duration_since(self.start).as_nanos() as u64;
        let interval = self.interval.as_nanos() as u64;
        let now = nanos(Instant::now());
        if now
            < self
                .last_report_hint
                .load(Ordering::Relaxed)
                .saturating_add(interval)
        {
            return;
        }
        let mut last = self.last_report.lock().unwrap_or_else(|e| e.into_inner());
        if now < last.saturating_add(interval) {
            return;
        }
        *last = now;
        self.last_report_hint.store(now, Ordering::Relaxed);
        // Sent under the lock so snapshots arrive in order.
        let _ = tx.send(self.snapshot());
    }

    /// Remembers that something could not be read. Entries removed during the walk
    /// are not missing from the total.
    fn unreadable(&self, error: Option<&io::Error>) {
        if error.is_none_or(|error| error.kind() != io::ErrorKind::NotFound) {
            self.incomplete.store(true, Ordering::Relaxed);
        }
    }

    /// Counts a directory entry after the mount check has been made.
    fn visit<'scope>(
        &'scope self,
        path: PathBuf,
        file_type: std::fs::FileType,
        skips: &'scope Skips,
        tx: &'scope mpsc::UnboundedSender<DirProgress>,
        scope: &rayon::Scope<'scope>,
    ) {
        if !self.keep_going() {
            return;
        }
        if !self.options.throttle.is_zero() {
            thread::sleep(self.options.throttle);
        }
        if file_type.is_file() {
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    self.files.fetch_add(1, Ordering::Relaxed);
                    self.bytes.fetch_add(metadata.len(), Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(err) => self.unreadable(Some(&err)),
            }
        } else if file_type.is_dir() {
            self.walk_dir(&path, skips, tx, scope);
        }
        self.report(tx);
    }

    /// Compares entry names before any metadata lookup, even on filesystems
    /// whose directory entries do not contain a file type.
    fn walk_dir<'scope>(
        &'scope self,
        path: &Path,
        skips: &'scope Skips,
        tx: &'scope mpsc::UnboundedSender<DirProgress>,
        scope: &rayon::Scope<'scope>,
    ) {
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(err) => return self.unreadable(Some(&err)),
        };
        for entry in entries {
            if !self.keep_going() {
                return;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    self.unreadable(Some(&err));
                    continue;
                }
            };
            let path = entry.path();
            if let Some(&incomplete) = skips.get(&path) {
                if incomplete {
                    self.incomplete.store(true, Ordering::Relaxed);
                }
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(err) => {
                    self.unreadable(Some(&err));
                    continue;
                }
            };
            scope.spawn(move |scope| self.visit(path, file_type, skips, tx, scope));
        }
    }

    /// Counts regular files below the selected root on blocking threads.
    fn walk(self: &Arc<Self>, path: &Path, tx: mpsc::UnboundedSender<DirProgress>) {
        let root = match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => {
                self.files.store(1, Ordering::Relaxed);
                self.bytes.store(metadata.len(), Ordering::Relaxed);
                return;
            }
            Ok(metadata) if metadata.is_dir() => match path.canonicalize() {
                Ok(root) => root,
                Err(_) => return self.unreadable(None),
            },
            Ok(_) => return,
            Err(_) => return self.unreadable(None),
        };
        let mounts = MountTable::current();
        #[cfg(test)]
        let mounts = self.options.mounts.as_deref().or(mounts.as_ref());
        #[cfg(not(test))]
        let mounts = mounts.as_ref();
        let Some(mounts) = mounts else {
            // A walk cannot safely distinguish storage from mount points.
            return self.unreadable(None);
        };
        let skips = mounts.skips_below(&root);

        let pool = match rayon::ThreadPoolBuilder::new()
            .num_threads(worker_count().min(self.options.max_workers))
            .build()
        {
            Ok(pool) => pool,
            Err(err) => {
                log::warn!("failed to start directory size workers: {err}");
                return self.unreadable(None);
            }
        };
        pool.scope(|scope| self.walk_dir(&root, &skips, &tx, scope));
    }
}

/// Stops the walk when the async caller is dropped before it finishes.
struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

/// Counts the regular files below `path` and sums their logical sizes in one walk,
/// without following symlinks.
///
/// `on_progress` receives running totals at most once per `interval`, plus the
/// totals of the finished walk as the last call. Returning `false` from it
/// abandons the walk, as does cancelling `controller`; no updates follow.
pub(crate) async fn calculate_dir_size(
    path: &Path,
    controller: Controller,
    interval: Duration,
    on_progress: impl FnMut(DirProgress) -> bool,
) -> Result<Total, OperationError> {
    let options = WalkOptions::default();
    calculate_dir_size_with(
        path,
        controller,
        interval,
        options,
        on_progress,
        &WALK_SLOTS,
    )
    .await
}

/// [`calculate_dir_size`] with its own options and limit on concurrent walks.
pub(crate) async fn calculate_dir_size_with(
    path: &Path,
    controller: Controller,
    interval: Duration,
    options: WalkOptions,
    mut on_progress: impl FnMut(DirProgress) -> bool,
    slots: &Arc<Semaphore>,
) -> Result<Total, OperationError> {
    let check = || async {
        controller
            .check()
            .await
            .map_err(|s| OperationError::from_state(s, &controller))
    };
    check().await?;
    // The permit travels with the walk, so a slot is free only once the walker
    // threads are gone, also when this future is dropped.
    let permit = slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|err| OperationError::from_err(err, &controller))?;
    check().await?;

    let shared = Arc::new(Shared {
        options,
        incomplete: AtomicBool::new(false),
        bytes: AtomicU64::new(0),
        files: AtomicU64::new(0),
        stop: AtomicBool::new(false),
        controller: controller.clone(),
        interval,
        start: Instant::now(),
        last_report: Mutex::new(0),
        last_report_hint: AtomicU64::new(0),
    });
    let _stop = StopOnDrop(shared.clone());

    let (tx, mut rx) = mpsc::unbounded_channel();
    let walker = tokio::task::spawn_blocking({
        let shared = shared.clone();
        let path = path.to_path_buf();
        move || {
            let _permit = permit;
            shared.walk(&path, tx);
        }
    });

    let mut reported = None;
    // The channel closes when the walk is over.
    while let Some(progress) = rx.recv().await {
        check().await?;
        reported = Some(progress);
        if !on_progress(progress) {
            return Err(OperationError::from_state(
                ControllerState::Cancelled,
                &controller,
            ));
        }
    }
    walker
        .await
        .map_err(|err| OperationError::from_err(err, &controller))?;

    // The walk also ends when cancelled; that is an error, not a total.
    check().await?;
    let total = shared.snapshot();
    if reported != Some(total) {
        on_progress(total);
    }
    Ok(Total {
        progress: total,
        incomplete: shared.incomplete.load(Ordering::Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io};

    /// The walk before the thread pool: `WalkDir` on the executor, one yield per entry.
    async fn legacy_calculate_dir_size(
        path: &Path,
        controller: Controller,
    ) -> Result<DirProgress, OperationError> {
        let mut total = DirProgress::default();
        for entry_res in walkdir::WalkDir::new(path) {
            controller
                .check()
                .await
                .map_err(|s| OperationError::from_state(s, &controller))?;
            if let Ok(entry) = entry_res
                && let Ok(metadata) = entry.metadata()
                && metadata.is_file()
            {
                total.files += 1;
                total.bytes += metadata.len();
            }
            tokio::task::yield_now().await;
        }
        Ok(total)
    }

    fn slots(permits: usize) -> Arc<Semaphore> {
        Arc::new(Semaphore::new(permits))
    }

    /// [`calculate_dir_size`] with its own limit on concurrent walks.
    async fn calculate_dir_size_limited(
        path: &Path,
        controller: Controller,
        interval: Duration,
        on_progress: impl FnMut(DirProgress) -> bool,
        slots: &Arc<Semaphore>,
    ) -> Result<DirProgress, OperationError> {
        let options = WalkOptions::default();
        calculate_dir_size_with(path, controller, interval, options, on_progress, slots)
            .await
            .map(|total| total.progress)
    }

    /// Walks with the production update interval and no other walks in the way.
    async fn new_total(path: &Path) -> DirProgress {
        calculate_dir_size_limited(
            path,
            Controller::default(),
            Duration::from_millis(100),
            |_| true,
            &slots(MAX_CONCURRENT_WALKS),
        )
        .await
        .expect("walk should finish")
    }

    /// Most files and folders a test may create, as AGENTS.md asks.
    const MAX_TREE_ENTRIES: usize = 20_000;

    /// `dirs` folders per level, three levels deep, `files` files in each leaf.
    fn build_tree(root: &Path, dirs: usize, files: usize) -> io::Result<u64> {
        let folders = dirs + dirs.pow(2) + dirs.pow(3);
        assert!(
            folders + dirs.pow(3) * files < MAX_TREE_ENTRIES,
            "a tree of {dirs} folders and {files} files per leaf is too big for a test"
        );
        let mut count = 0;
        for a in 0..dirs {
            for b in 0..dirs {
                for c in 0..dirs {
                    let leaf = root.join(format!("a{a}/b{b}/c{c}"));
                    fs::create_dir_all(&leaf)?;
                    for f in 0..files {
                        fs::write(leaf.join(format!("f{f}")), vec![b'x'; 1 + f % 7])?;
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }

    #[tokio::test]
    async fn matches_legacy_walk_on_awkward_tree() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let p = root.path();
        build_tree(p, 2, 3)?;
        fs::create_dir_all(p.join("empty/also_empty"))?;
        // Files that `ignore` would skip with its default filters.
        fs::write(p.join(".hidden"), vec![0u8; 700])?;
        fs::write(p.join("skipped"), vec![0u8; 300])?;
        fs::write(p.join(".gitignore"), "skipped\n")?;
        fs::write(p.join(".ignore"), "a0/b0/c0/f1\n")?;
        fs::write(outside.path().join("big"), vec![0u8; 100_000])?;
        fs::create_dir_all(outside.path().join("dir"))?;
        fs::write(outside.path().join("dir/inner"), vec![0u8; 5_000])?;
        use std::os::unix::fs::{PermissionsExt, symlink};
        symlink(outside.path().join("big"), p.join("link_file"))?;
        symlink(outside.path().join("dir"), p.join("link_dir"))?;
        symlink(outside.path().join("missing"), p.join("link_dangling"))?;
        // A loop: a link back to its own ancestor, and two links to each other.
        symlink(p, p.join("a0/b0/loop_up"))?;
        symlink(p.join("loop_b"), p.join("loop_a"))?;
        symlink(p.join("loop_a"), p.join("loop_b"))?;
        // An unreadable directory (a no-op for root, which can read anything).
        let locked = p.join("a1/locked");
        fs::create_dir_all(&locked)?;
        fs::write(locked.join("hidden"), vec![0u8; 9_000])?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;

        let expected = legacy_calculate_dir_size(p, Controller::default())
            .await
            .expect("legacy walk");
        let actual = new_total(p).await;
        // A root symlink is followed, as the old walk did.
        let links = tempfile::tempdir()?;
        let link = links.path().join("root_link");
        std::os::unix::fs::symlink(p, &link)?;
        let via_link = new_total(&link).await;

        fs::set_permissions(p.join("a1/locked"), fs::Permissions::from_mode(0o755))?;
        assert_eq!(actual, expected);
        assert_eq!(via_link, expected);
        // The links resolve to 105 kB of files that must not be counted.
        assert!(actual.bytes < 100_000, "{actual:?}");
        assert!(actual.files > 0);
        Ok(())
    }

    #[tokio::test]
    async fn counts_a_single_file_and_missing_root() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("one");
        fs::write(&file, vec![0u8; 42])?;
        assert_eq!(
            new_total(&file).await,
            legacy_calculate_dir_size(&file, Controller::default())
                .await
                .expect("legacy")
        );
        let missing = root.path().join("missing");
        assert_eq!(new_total(&missing).await, DirProgress::default());
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_mid_walk_stops_a_large_walk_promptly() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let files = build_tree(root.path(), 7, 40)?; // 13,720 files

        let start = Instant::now();
        let full = new_total(root.path()).await;
        let full_time = start.elapsed();
        assert_eq!(full.files, files, "folders are not files");

        let controller = Controller::default();
        let handle = controller.clone();
        let mut calls = 0;
        let start = Instant::now();
        let result = calculate_dir_size_limited(
            root.path(),
            controller,
            Duration::ZERO,
            |_| {
                calls += 1;
                // Cancel once the walk is under way.
                if calls == 10 {
                    handle.cancel();
                }
                true
            },
            &slots(MAX_CONCURRENT_WALKS),
        )
        .await;
        let cancelled_time = start.elapsed();
        assert!(result.is_err());
        assert_eq!(calls, 10, "no updates after cancelling");
        assert!(handle.is_cancelled());
        assert!(
            cancelled_time < full_time,
            "cancelled walk took {cancelled_time:?}, a full one {full_time:?}"
        );
        Ok(())
    }

    /// Waits until `slots` has all `permits` back, i.e. no walker thread is left.
    async fn all_walks_ended(slots: &Semaphore, permits: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while slots.available_permits() < permits {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("walker threads should end");
    }

    #[tokio::test]
    async fn dropping_the_walk_stops_the_workers() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        build_tree(root.path(), 7, 40)?;
        let slots = slots(1);
        let controller = Controller::default();
        let handle = controller.clone();
        let mut walk = Box::pin(calculate_dir_size_limited(
            root.path(),
            controller,
            Duration::ZERO,
            |_| {
                // Hold the walkers mid-walk, so only the drop can end them.
                handle.pause();
                true
            },
            &slots,
        ));
        // The first poll takes the slot and starts the walkers. Looking right then, not after the
        // pause below has settled, keeps a walker that free-runs to the end on a loaded machine
        // from handing the slot back before it is checked.
        assert!(
            tokio::time::timeout(Duration::ZERO, &mut walk)
                .await
                .is_err(),
            "the walk has just started"
        );
        assert_eq!(slots.available_permits(), 0, "the walkers are running");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut walk)
                .await
                .is_err(),
            "a paused walk does not finish"
        );

        // Abandon it as a replaced subscription would.
        drop(walk);
        all_walks_ended(&slots, 1).await;
        Ok(())
    }

    #[tokio::test]
    async fn walks_wait_for_a_free_slot() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        build_tree(root.path(), 3, 5)?;
        let expected = new_total(root.path()).await;
        let slots = slots(1);
        let busy = slots.clone().acquire_owned().await.expect("permit");

        let mut calls = 0;
        let mut walk = Box::pin(calculate_dir_size_limited(
            root.path(),
            Controller::default(),
            Duration::ZERO,
            |_| {
                calls += 1;
                true
            },
            &slots,
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut walk)
                .await
                .is_err(),
            "no slot, no walk"
        );
        drop(busy);
        assert_eq!(walk.await.expect("walk should finish"), expected);
        assert!(calls > 0);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_walks_share_the_limit() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        build_tree(root.path(), 3, 5)?;
        let expected = new_total(root.path()).await;
        let slots = slots(1);

        let walks = (0..8).map(|_| async {
            let mut saw_held_permit = false;
            let total = calculate_dir_size_with(
                root.path(),
                Controller::default(),
                Duration::ZERO,
                WalkOptions {
                    max_workers: 1,
                    throttle: Duration::from_millis(1),
                    ..WalkOptions::default()
                },
                |_| {
                    saw_held_permit |= slots.available_permits() == 0;
                    true
                },
                &slots,
            )
            .await
            .expect("walk should finish");
            (total.progress, saw_held_permit)
        });
        for (total, saw_held_permit) in cosmic::iced::futures::future::join_all(walks).await {
            assert_eq!(total, expected);
            // Buffered progress can be delivered after the workers returned the permit.
            assert!(saw_held_permit, "the walk must acquire a slot");
        }
        all_walks_ended(&slots, 1).await;
        Ok(())
    }

    /// Wall-clock comparison of the old and new walks on 17,280 files; see
    /// DEVELOPMENT.md. See the timings with
    /// `cargo test --package astrofarer --lib dir_size::tests::bench -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "a benchmark: its verdict depends on the load of the machine"]
    async fn bench_17k_files() -> io::Result<()> {
        let root = match std::env::var_os("DIR_SIZE_BENCH_DIR") {
            Some(dir) => tempfile::tempdir_in(dir)?,
            None => tempfile::tempdir()?,
        };
        let files = build_tree(root.path(), 6, 80)?;
        assert_eq!(files, 17_280);
        let p = root.path();

        // Warm the page and dentry caches, and check both agree.
        let expected = legacy_calculate_dir_size(p, Controller::default())
            .await
            .expect("legacy");
        assert_eq!(new_total(p).await, expected);

        let mut old = Vec::new();
        let mut new = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let total = legacy_calculate_dir_size(p, Controller::default())
                .await
                .expect("legacy");
            old.push(start.elapsed());
            assert_eq!(total, expected);

            let start = Instant::now();
            let total = new_total(p).await;
            new.push(start.elapsed());
            assert_eq!(total, expected);
        }
        old.sort();
        new.sort();
        println!(
            "{files} files, up to {} workers: legacy median {:?} (best {:?}), new median {:?} (best {:?})",
            worker_count(),
            old[old.len() / 2],
            old[0],
            new[new.len() / 2],
            new[0],
        );
        assert!(new[new.len() / 2] < old[old.len() / 2]);
        Ok(())
    }
}
