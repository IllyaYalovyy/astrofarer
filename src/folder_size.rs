//! Total folder sizes for the list view Size column, off unless the user asks.
//!
//! Each tab counts at most [`MAX_JOBS`] of the folders it shows, visible ones first.
//! Its walks are cancelled by dropping them, so none outlives the tab or the
//! location. Finished sizes are cached for the session until something reports a
//! change below the folder.

use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::{Subscription, stream};
use notify_debouncer_full::DebouncedEvent;
use rustc_hash::FxHashMap;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use tokio::sync::Semaphore;

use crate::dir_size::{Skips, Total, WalkOptions, calculate_dir_size_with};
use crate::item::{DirProgress, FsKind};
use crate::operation::{Controller, Operation};
use crate::tab::Message;
use crate::{fl, format_size};

/// Most folders one tab counts at once, and most walked at once by all tabs together.
pub(crate) const MAX_JOBS: usize = 2;

/// Most threads that walk one folder for the list, to leave room for browsing.
const MAX_WORKERS: usize = 4;

/// Longest a running total is withheld from the list.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Separate from the slots of the details pane, which must not wait for the list.
static WALK_SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_JOBS)));

static SESSION_CACHE: LazyLock<Arc<SizeCache>> = LazyLock::new(Arc::default);

static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

/// Sizes counted since the application started.
pub(crate) fn session_cache() -> &'static Arc<SizeCache> {
    &SESSION_CACHE
}

/// Outcome of counting one folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderSize {
    /// Bytes of all regular files below the folder.
    Complete(u64),
    /// Parts could not be read; the folder holds at least this much.
    Partial(u64),
    /// Nothing is known about the size.
    Unknown,
    /// A symlink, which is not followed. The list shows it as with the setting off.
    NotCounted,
}

impl From<Total> for FolderSize {
    fn from(total: Total) -> Self {
        match (total.incomplete, total.progress.bytes) {
            (false, bytes) => Self::Complete(bytes),
            (true, 0) => Self::Unknown,
            (true, bytes) => Self::Partial(bytes),
        }
    }
}

/// What the Size cell of a folder shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SizeCell {
    /// Not started yet.
    Waiting,
    /// Running total of the walk in progress.
    Counting(u64),
    Counted(u64),
    Partial(u64),
    Unknown,
}

impl SizeCell {
    /// The size the folder sorts by, once there is one.
    pub fn bytes(self) -> Option<u64> {
        match self {
            Self::Counted(bytes) | Self::Partial(bytes) => Some(bytes),
            Self::Waiting | Self::Counting(_) | Self::Unknown => None,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Waiting => fl!("folder-size-waiting"),
            Self::Counting(bytes) => fl!("folder-size-counting", size = format_size(bytes)),
            Self::Counted(bytes) => format_size(bytes),
            Self::Partial(bytes) => fl!("folder-size-partial", size = format_size(bytes)),
            Self::Unknown => fl!("folder-size-unknown"),
        }
    }
}

/// What a row sorts by in the Size column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SizeKey {
    pub is_dir: bool,
    /// `None` for a folder without a size: waiting, being counted or unknown.
    pub bytes: Option<u64>,
}

/// Orders rows by size. Folders and files compare by bytes; `folders_first` keeps
/// folders above files as in the other columns. Rows without a size go last in both
/// directions, so a running count does not move them. Equal rows are left to the
/// caller to order by name.
pub(crate) fn compare_sizes(
    a: SizeKey,
    b: SizeKey,
    ascending: bool,
    folders_first: bool,
) -> Ordering {
    let folders = if folders_first {
        b.is_dir.cmp(&a.is_dir)
    } else {
        Ordering::Equal
    };
    folders.then_with(|| match (a.bytes, b.bytes) {
        (Some(a), Some(b)) if ascending => a.cmp(&b),
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MountKind {
    Local,
    /// Network storage, or something that may mount it when looked at.
    Remote,
    /// Kernel and desktop interfaces, which take up no storage.
    Virtual,
}

fn mount_kind(fs_type: &str) -> MountKind {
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

/// Mount points in mount order.
#[derive(Debug, Default)]
struct MountTable(Vec<(PathBuf, MountKind)>);

impl MountTable {
    /// The mounts of this moment. Reading them does not touch any of them.
    #[cfg(target_os = "linux")]
    fn current() -> Self {
        match procfs::process::Process::myself().and_then(|process| process.mountinfo()) {
            Ok(mounts) => Self(
                mounts
                    .into_iter()
                    .map(|mount| (mount.mount_point, mount_kind(&mount.fs_type)))
                    .collect(),
            ),
            Err(err) => {
                // Without the table nothing is known to be local, so nothing is counted.
                log::warn!("failed to get mount info: {err}");
                Self(vec![(PathBuf::from("/"), MountKind::Remote)])
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn current() -> Self {
        Self::default()
    }

    /// Kind of the filesystem holding `path`: that of the innermost mount, and the
    /// latest of several on the same point.
    fn kind_of(&self, path: &Path) -> MountKind {
        self.0
            .iter()
            .filter(|(point, _)| path.starts_with(point))
            .max_by_key(|(point, _)| point.components().count())
            .map_or(MountKind::Local, |&(_, kind)| kind)
    }

    /// Mount points below `root` that a walk must not enter.
    fn skips_below(&self, root: &Path) -> Skips {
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

/// What may be counted at one location.
#[derive(Debug)]
struct Scope {
    location: PathBuf,
    /// The location is on local storage and outside the trash.
    countable: bool,
    /// Mount points below the location that are not local storage.
    skips: Arc<Skips>,
}

impl Scope {
    fn new(location: &Path, mounts: &MountTable) -> Self {
        let countable =
            mounts.kind_of(location) == MountKind::Local && !crate::trash::is_trash_path(location);
        Self {
            location: location.to_path_buf(),
            countable,
            skips: Arc::new(mounts.skips_below(location)),
        }
    }
}

#[derive(Debug, Default)]
struct CacheState {
    /// Size and the folder's own modification time when it was counted.
    entries: BTreeMap<PathBuf, (FolderSize, Option<SystemTime>)>,
    /// Walks in progress, and whether a change below them was reported since they began.
    counting: FxHashMap<u64, (PathBuf, bool)>,
}

/// Counted folder sizes by path, shared by all tabs.
#[derive(Debug, Default)]
pub(crate) struct SizeCache {
    state: Mutex<CacheState>,
    walks_started: AtomicU64,
}

impl SizeCache {
    fn state(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The cached size, unless the folder itself was modified since.
    fn get(&self, path: &Path, modified: Option<SystemTime>) -> Option<FolderSize> {
        let mut state = self.state();
        let &(size, counted_at) = state.entries.get(path)?;
        if counted_at == modified {
            Some(size)
        } else {
            state.entries.remove(path);
            None
        }
    }

    fn begin(&self, id: u64, path: &Path) {
        self.state()
            .counting
            .insert(id, (path.to_path_buf(), false));
    }

    /// Caches the result of a walk, unless it is already out of date.
    fn finish(&self, id: u64, size: FolderSize, modified: Option<SystemTime>) {
        let mut state = self.state();
        if let Some((path, false)) = state.counting.remove(&id) {
            state.entries.insert(path, (size, modified));
        }
    }

    fn end(&self, id: u64) {
        self.state().counting.remove(&id);
    }

    fn is_outdated(&self, id: u64) -> bool {
        self.state()
            .counting
            .get(&id)
            .is_some_and(|&(_, outdated)| outdated)
    }

    /// Forgets every size that a change of `changed` affects: that of the path, of the
    /// folders containing it and of everything below it.
    pub fn invalidate(&self, changed: &Path) {
        let mut state = self.state();
        for path in changed.ancestors() {
            state.entries.remove(path);
        }
        let below: Vec<PathBuf> = state
            .entries
            .range(changed.to_path_buf()..)
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(changed))
            .cloned()
            .collect();
        for path in below {
            state.entries.remove(&path);
        }
        for (path, outdated) in state.counting.values_mut() {
            *outdated |= path.starts_with(changed) || changed.starts_with(&path);
        }
    }

    /// Applies what the file watcher reported.
    pub fn invalidate_events(&self, events: &[DebouncedEvent]) {
        for event in events {
            if event.need_rescan() {
                // The watcher lost track of what changed.
                let mut state = self.state();
                state.entries.clear();
                state
                    .counting
                    .values_mut()
                    .for_each(|(_, outdated)| *outdated = true);
            } else if !event.kind.is_access() {
                for path in &event.paths {
                    self.invalidate(path);
                }
            }
        }
    }

    /// Walks started so far.
    #[cfg(test)]
    pub fn walks_started(&self) -> u64 {
        self.walks_started.load(AtomicOrdering::SeqCst)
    }
}

/// Paths whose contents a file operation changes, apart from those it selects.
pub(crate) fn changed_by(operation: &Operation) -> Vec<PathBuf> {
    let trash = || dirs::data_dir().map(|dir| dir.join("Trash"));
    let inside = |paths: &[PathBuf], to: &Path| -> Vec<PathBuf> {
        paths
            .iter()
            .filter_map(|from| from.file_name().map(|name| to.join(name)))
            .collect()
    };
    match operation {
        Operation::Compress { to, .. } => vec![to.clone()],
        Operation::Copy { paths, to } => inside(paths, to),
        // Naming what would be created, rather than `to`, keeps the sizes of its neighbors
        Operation::Extract { paths, to, .. } => inside(paths, to),
        Operation::Move { paths, to, .. } => {
            let mut changed = inside(paths, to);
            changed.extend_from_slice(paths);
            changed
        }
        Operation::Delete { paths } => paths.iter().cloned().chain(trash()).collect(),
        Operation::DeleteTrash { .. } | Operation::EmptyTrash | Operation::Restore { .. } => {
            trash().into_iter().collect()
        }
        Operation::NewFile { path }
        | Operation::NewFolder { path }
        | Operation::SetExecutableAndLaunch { path }
        | Operation::SetPermissions { path, .. } => vec![path.clone()],
        Operation::PermanentlyDelete { paths } => paths.to_vec(),
        Operation::Rename { from, to } => vec![from.clone(), to.clone()],
        Operation::RemoveFromRecents { .. } | Operation::Verify { .. } => Vec::new(),
    }
}

/// One folder being counted. Dropping it cancels the walk.
#[derive(Debug)]
struct Job {
    id: u64,
    path: PathBuf,
    modified: Option<SystemTime>,
    controller: Controller,
    progress: DirProgress,
    cache: Arc<SizeCache>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.controller.cancel();
        self.cache.end(self.id);
    }
}

/// The folder sizes of one tab.
#[derive(Debug)]
pub(crate) struct FolderSizes {
    pub(crate) cache: Arc<SizeCache>,
    pub(crate) slots: Arc<Semaphore>,
    /// Slows walks down so that tests can watch them; zero otherwise.
    pub(crate) throttle: Duration,
    scope: Option<Scope>,
    jobs: Vec<Job>,
    /// Sizes shown at the current location.
    results: FxHashMap<PathBuf, FolderSize>,
}

impl Default for FolderSizes {
    fn default() -> Self {
        Self {
            cache: session_cache().clone(),
            slots: WALK_SLOTS.clone(),
            throttle: Duration::ZERO,
            scope: None,
            jobs: Vec::new(),
            results: FxHashMap::default(),
        }
    }
}

impl FolderSizes {
    fn scope(&mut self, location: &Path) -> &Scope {
        if self
            .scope
            .as_ref()
            .is_some_and(|scope| scope.location != location)
        {
            self.stop();
        }
        self.scope
            .get_or_insert_with(|| Scope::new(location, &MountTable::current()))
    }

    /// Whether folders at `location` are counted.
    pub fn countable(&mut self, location: &Path) -> bool {
        self.scope(location).countable
    }

    /// Whether `path` is a mount point that is not local storage.
    pub fn is_skipped(&self, path: &Path) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| scope.skips.contains_key(path))
    }

    /// Cancels all walks and forgets the shown sizes.
    pub fn stop(&mut self) {
        self.jobs.clear();
        self.results.clear();
        self.scope = None;
    }

    /// Looks up everything again, after the location was rescanned or files changed.
    /// Walks go on unless a change below their folder was reported.
    pub fn refresh(&mut self) {
        self.jobs.retain(|job| !job.cache.is_outdated(job.id));
        self.results.clear();
        self.scope = None;
    }

    /// Cancels the walks of folders that are no longer shown.
    pub fn retain_jobs(&mut self, mut shown: impl FnMut(&Path) -> bool) {
        self.jobs.retain(|job| shown(&job.path));
    }

    /// Whether `path` needs no new walk: it is being counted or its size is known.
    pub fn has(&mut self, path: &Path, modified: Option<SystemTime>) -> bool {
        if self.results.contains_key(path) || self.jobs.iter().any(|job| job.path == path) {
            return true;
        }
        let Some(size) = self.cache.get(path, modified) else {
            return false;
        };
        self.results.insert(path.to_path_buf(), size);
        true
    }

    pub fn free_jobs(&self) -> usize {
        MAX_JOBS.saturating_sub(self.jobs.len())
    }

    pub fn start(&mut self, path: PathBuf, modified: Option<SystemTime>) {
        let id = NEXT_JOB.fetch_add(1, AtomicOrdering::Relaxed);
        self.cache.begin(id, &path);
        self.jobs.push(Job {
            id,
            path,
            modified,
            controller: Controller::default(),
            progress: DirProgress::default(),
            cache: self.cache.clone(),
        });
    }

    /// The cell of a countable folder; `None` to show it as with the setting off.
    pub fn cell(&self, path: &Path) -> Option<SizeCell> {
        if let Some(job) = self.jobs.iter().find(|job| job.path == path) {
            return Some(SizeCell::Counting(job.progress.bytes));
        }
        match self.results.get(path) {
            Some(&FolderSize::Complete(bytes)) => Some(SizeCell::Counted(bytes)),
            Some(&FolderSize::Partial(bytes)) => Some(SizeCell::Partial(bytes)),
            Some(FolderSize::Unknown) => Some(SizeCell::Unknown),
            Some(FolderSize::NotCounted) => None,
            None => Some(SizeCell::Waiting),
        }
    }

    /// Takes the running total of a walk; late ones of cancelled walks are ignored.
    pub fn progress(&mut self, id: u64, progress: DirProgress) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.progress = progress;
        }
    }

    /// Takes the result of a walk; late ones of cancelled walks are ignored.
    pub fn counted(&mut self, id: u64, size: FolderSize) {
        let Some(i) = self.jobs.iter().position(|job| job.id == id) else {
            return;
        };
        self.cache.finish(id, size, self.jobs[i].modified);
        let job = self.jobs.remove(i);
        self.results.insert(job.path.clone(), size);
    }

    /// The folders being counted, with the identifiers their messages carry.
    #[cfg(test)]
    pub fn counting(&self) -> Vec<(u64, PathBuf)> {
        self.jobs
            .iter()
            .map(|job| (job.id, job.path.clone()))
            .collect()
    }

    /// The walks to run. Leaving one out of the application's subscriptions stops it.
    pub fn subscriptions(&self) -> impl Iterator<Item = Subscription<Message>> + '_ {
        self.jobs.iter().map(|job| {
            let walk = Walk {
                id: job.id,
                path: job.path.clone(),
                controller: job.controller.clone(),
                skips: self
                    .scope
                    .as_ref()
                    .map(|scope| scope.skips.clone())
                    .unwrap_or_default(),
                slots: self.slots.clone(),
                throttle: self.throttle,
                cache: self.cache.clone(),
            };
            Subscription::run_with(walk, run_walk)
        })
    }
}

#[derive(Clone)]
struct Walk {
    id: u64,
    path: PathBuf,
    controller: Controller,
    skips: Arc<Skips>,
    slots: Arc<Semaphore>,
    throttle: Duration,
    cache: Arc<SizeCache>,
}

impl Hash for Walk {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "folder size".hash(state);
        self.id.hash(state);
    }
}

fn run_walk(walk: &Walk) -> impl futures::Stream<Item = Message> + use<> {
    let walk = walk.clone();
    stream::channel(
        1,
        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
            walk.cache
                .walks_started
                .fetch_add(1, AtomicOrdering::SeqCst);
            let mut progress_output = output.clone();
            let id = walk.id;
            let size = count(walk, |progress| {
                // A full channel only skips this update; a closed one ends the walk.
                progress_output
                    .try_send(Message::FolderSizeProgress(id, progress))
                    .map_or_else(|err| !err.is_disconnected(), |()| true)
            })
            .await;
            if let Some(size) = size
                && let Err(err) = output.send(Message::FolderSizeCounted(id, size)).await
            {
                log::warn!("failed to send folder size: {err}");
            }
            std::future::pending().await
        },
    )
}

/// Counts one folder; `None` if cancelled.
async fn count(walk: Walk, on_progress: impl FnMut(DirProgress) -> bool) -> Option<FolderSize> {
    let path = walk.path.clone();
    match tokio::task::spawn_blocking(move || std::fs::symlink_metadata(path)).await {
        Ok(Ok(metadata)) if metadata.is_dir() => {}
        Ok(Ok(_)) => return Some(FolderSize::NotCounted),
        _ => return Some(FolderSize::Unknown),
    }
    let options = WalkOptions {
        skips: walk.skips,
        max_workers: MAX_WORKERS,
        throttle: walk.throttle,
    };
    let result = calculate_dir_size_with(
        &walk.path,
        walk.controller.clone(),
        PROGRESS_INTERVAL,
        options,
        on_progress,
        &walk.slots,
    )
    .await;
    match result {
        Ok(total) => Some(total.into()),
        Err(_) if walk.controller.is_cancelled() => None,
        Err(err) => {
            log::warn!("failed to count {}: {err}", walk.path.display());
            Some(FolderSize::Unknown)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify_debouncer_full::notify::{self, RecursiveMode};
    use notify_debouncer_full::{DebounceEventResult, new_debouncer};
    use std::{fs, io};

    fn file(bytes: u64) -> SizeKey {
        SizeKey {
            is_dir: false,
            bytes: Some(bytes),
        }
    }

    fn folder(bytes: Option<u64>) -> SizeKey {
        SizeKey {
            is_dir: true,
            bytes,
        }
    }

    fn sorted(rows: &[SizeKey], ascending: bool, folders_first: bool) -> Vec<SizeKey> {
        let mut rows = rows.to_vec();
        rows.sort_by(|&a, &b| compare_sizes(a, b, ascending, folders_first));
        rows
    }

    #[test]
    fn size_order_mixes_files_and_folders_and_puts_unsized_folders_last() {
        let rows = [
            folder(None),
            file(30),
            folder(Some(40)),
            file(10),
            folder(Some(20)),
        ];
        assert_eq!(
            sorted(&rows, true, false),
            [
                file(10),
                folder(Some(20)),
                file(30),
                folder(Some(40)),
                folder(None)
            ]
        );
        assert_eq!(
            sorted(&rows, false, false),
            [
                folder(Some(40)),
                file(30),
                folder(Some(20)),
                file(10),
                folder(None)
            ]
        );
    }

    #[test]
    fn size_order_keeps_folders_first_when_asked() {
        let rows = [file(100), folder(None), folder(Some(5)), folder(Some(50))];
        assert_eq!(
            sorted(&rows, true, true),
            [folder(Some(5)), folder(Some(50)), folder(None), file(100)]
        );
        assert_eq!(
            sorted(&rows, false, true),
            [folder(Some(50)), folder(Some(5)), folder(None), file(100)]
        );
        // Two folders still being counted are left for the name to decide.
        assert_eq!(
            compare_sizes(folder(None), folder(None), true, true),
            Ordering::Equal
        );
    }

    #[test]
    fn cells_sort_by_size_only_once_there_is_one() {
        assert_eq!(SizeCell::Counted(3).bytes(), Some(3));
        assert_eq!(SizeCell::Partial(2).bytes(), Some(2));
        for cell in [SizeCell::Waiting, SizeCell::Counting(9), SizeCell::Unknown] {
            assert_eq!(cell.bytes(), None, "{cell:?}");
        }
        let total = |incomplete, bytes| {
            FolderSize::from(Total {
                progress: DirProgress { bytes, files: 1 },
                incomplete,
            })
        };
        assert_eq!(total(false, 0), FolderSize::Complete(0));
        assert_eq!(total(true, 7), FolderSize::Partial(7));
        assert_eq!(total(true, 0), FolderSize::Unknown);
    }

    #[test]
    fn only_local_storage_is_counted() {
        let mounts = MountTable(
            [
                ("/", "btrfs"),
                ("/proc", "proc"),
                ("/home", "btrfs"),
                ("/home/u/nas", "nfs4"),
                ("/home/u/smb", "smb3"),
                ("/home/u/ssh", "fuse.sshfs"),
                ("/home/u/usb", "fuseblk"),
                ("/home/u/auto", "autofs"),
                ("/run/user/1000/gvfs", "fuse.gvfsd-fuse"),
                // Mounted over: the latest counts
                ("/net", "autofs"),
                ("/net", "ext4"),
                ("/srv", "ext4"),
                ("/srv", "cifs"),
            ]
            .map(|(point, fs_type)| (PathBuf::from(point), mount_kind(fs_type)))
            .into(),
        );
        for local in [
            "/",
            "/home/u",
            "/home/u/usb/photos",
            "/net/x",
            "/home/u/nas2",
        ] {
            assert!(Scope::new(Path::new(local), &mounts).countable, "{local}");
        }
        for other in [
            "/proc/1",
            "/home/u/nas",
            "/home/u/nas/deep",
            "/home/u/smb",
            "/home/u/smb/deep",
            "/home/u/ssh",
            "/home/u/auto",
            "/run/user/1000/gvfs/smb-share",
            "/srv/data",
        ] {
            assert!(!Scope::new(Path::new(other), &mounts).countable, "{other}");
        }
        let skips = Scope::new(Path::new("/home/u"), &mounts).skips;
        let mut skipped: Vec<_> = skips.iter().collect();
        skipped.sort();
        let nas = PathBuf::from("/home/u/nas");
        let ssh = PathBuf::from("/home/u/ssh");
        let auto = PathBuf::from("/home/u/auto");
        let smb = PathBuf::from("/home/u/smb");
        assert_eq!(
            skipped,
            [(&auto, &true), (&nas, &true), (&smb, &true), (&ssh, &true)]
        );
        // Virtual filesystems hold nothing, so leaving them out loses nothing.
        let root = Scope::new(Path::new("/"), &mounts).skips;
        assert_eq!(root.get(Path::new("/proc")), Some(&false));
    }

    #[test]
    fn trash_folders_are_not_countable() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let files = dir.path().join("Trash/files");
        fs::create_dir_all(&files)?;
        fs::create_dir(dir.path().join("Trash/info"))?;
        assert!(!Scope::new(&files, &MountTable::default()).countable);
        assert!(Scope::new(dir.path(), &MountTable::default()).countable);
        Ok(())
    }

    fn walk_of(path: &Path, skips: Skips) -> Walk {
        Walk {
            id: 0,
            path: path.to_path_buf(),
            controller: Controller::default(),
            skips: Arc::new(skips),
            slots: Arc::new(Semaphore::new(1)),
            throttle: Duration::ZERO,
            cache: Arc::default(),
        }
    }

    async fn counted(path: &Path, skips: Skips) -> FolderSize {
        count(walk_of(path, skips), |_| true)
            .await
            .expect("not cancelled")
    }

    #[tokio::test]
    async fn counts_report_what_could_not_be_read() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for folder in ["whole/sub", "partial/locked", "locked"] {
            fs::create_dir_all(root.join(folder))?;
        }
        fs::write(root.join("whole/sub/a"), [0; 300])?;
        fs::write(root.join("partial/b"), [0; 200])?;
        fs::write(root.join("locked/c"), [0; 100])?;
        symlink(root.join("whole"), root.join("link"))?;
        let lock = |mode: u32| {
            for folder in ["partial/locked", "locked"] {
                fs::set_permissions(root.join(folder), fs::Permissions::from_mode(mode))?;
            }
            io::Result::Ok(())
        };
        lock(0o000)?;
        // Root reads anything, so there is nothing to report to it.
        let privileged = fs::read_dir(root.join("locked")).is_ok();
        let whole = counted(&root.join("whole"), Skips::default()).await;
        let partial = counted(&root.join("partial"), Skips::default()).await;
        let locked = counted(&root.join("locked"), Skips::default()).await;
        let link = counted(&root.join("link"), Skips::default()).await;
        let missing = counted(&root.join("missing"), Skips::default()).await;
        lock(0o755)?;

        assert_eq!(whole, FolderSize::Complete(300));
        if !privileged {
            assert_eq!(partial, FolderSize::Partial(200));
            assert_eq!(locked, FolderSize::Unknown);
        }
        assert_eq!(link, FolderSize::NotCounted);
        assert_eq!(missing, FolderSize::Unknown);
        Ok(())
    }

    #[tokio::test]
    async fn walks_do_not_enter_skipped_mounts() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        for folder in ["remote", "virtual"] {
            fs::create_dir(root.join(folder))?;
            fs::write(root.join(folder).join("big"), [0; 5000])?;
        }
        fs::write(root.join("own"), [0; 10])?;

        let skips = Skips::from_iter([(root.join("virtual"), false)]);
        assert_eq!(counted(&root, skips).await, FolderSize::Complete(5010));
        let skips = Skips::from_iter([(root.join("virtual"), false), (root.join("remote"), true)]);
        assert_eq!(counted(&root, skips).await, FolderSize::Partial(10));
        Ok(())
    }

    #[test]
    fn invalidation_drops_the_folder_its_parents_and_its_contents() {
        let cache = SizeCache::default();
        let paths = ["/a", "/a/b", "/a/b/c", "/a/b-sibling", "/a/z", "/other"];
        for (id, path) in paths.iter().enumerate() {
            cache.begin(id as u64, Path::new(path));
            cache.finish(id as u64, FolderSize::Complete(1), None);
        }
        // Walks under way: one above the change and one unrelated.
        cache.begin(100, Path::new("/a"));
        cache.begin(101, Path::new("/other"));

        cache.invalidate(Path::new("/a/b"));

        let cached: Vec<_> = paths
            .iter()
            .filter(|path| cache.get(Path::new(path), None).is_some())
            .collect();
        assert_eq!(cached, [&"/a/b-sibling", &"/a/z", &"/other"]);
        assert!(cache.is_outdated(100));
        assert!(!cache.is_outdated(101));
        // A walk that missed the change is shown but not kept.
        cache.finish(100, FolderSize::Complete(2), None);
        assert_eq!(cache.get(Path::new("/a"), None), None);
    }

    #[test]
    fn a_modified_folder_is_not_served_from_the_cache() {
        let cache = SizeCache::default();
        let then = Some(SystemTime::UNIX_EPOCH);
        let now = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        cache.begin(1, Path::new("/a"));
        cache.finish(1, FolderSize::Complete(1), then);
        assert_eq!(
            cache.get(Path::new("/a"), then),
            Some(FolderSize::Complete(1))
        );
        assert_eq!(cache.get(Path::new("/a"), now), None);
        assert_eq!(cache.get(Path::new("/a"), then), None);
    }

    #[test]
    fn file_watcher_events_invalidate_the_folders_above_the_change() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let deep = root.join("changed/deeper");
        let untouched = root.join("untouched");
        fs::create_dir_all(&deep)?;
        fs::create_dir(&untouched)?;
        let cache = SizeCache::default();
        for (id, path) in [&root.join("changed"), &untouched].into_iter().enumerate() {
            cache.begin(id as u64, path);
            cache.finish(id as u64, FolderSize::Complete(1), None);
        }

        // The watcher of a tab showing the deeper folder, set up as the application's.
        let (sender, receiver) = std::sync::mpsc::channel::<DebounceEventResult>();
        let mut watcher =
            new_debouncer(Duration::from_millis(50), None, sender).map_err(io::Error::other)?;
        watcher
            .watch(&deep, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        fs::write(deep.join("new"), "data")?;
        let events = loop {
            let events = receiver
                .recv_timeout(Duration::from_secs(10))
                .expect("the watcher should report the new file")
                .expect("events");
            if events
                .iter()
                .any(|event| matches!(event.kind, notify::EventKind::Create(_)))
            {
                break events;
            }
        };
        cache.invalidate_events(&events);

        assert_eq!(cache.get(&root.join("changed"), None), None);
        assert_eq!(cache.get(&untouched, None), Some(FolderSize::Complete(1)));
        Ok(())
    }

    #[test]
    fn operations_name_what_they_change() {
        let path = |p: &str| PathBuf::from(p);
        let moved = changed_by(&Operation::Move {
            paths: vec![path("/a/file")],
            to: path("/b"),
            cross_device_copy: false,
        });
        assert_eq!(moved, [path("/b/file"), path("/a/file")]);
        let copied = changed_by(&Operation::Copy {
            paths: vec![path("/a/file")],
            to: path("/b"),
        });
        assert_eq!(copied, [path("/b/file")]);
    }
}
