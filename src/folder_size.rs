//! Total folder sizes for the list view Size column, counted when the user asks.
//!
//! Each tab counts at most [`MAX_JOBS`] of the folders asked for, visible ones
//! first. Its walks are cancelled by dropping them, so none outlives the tab or the
//! location. Sizes belong to the tab's current listing: leaving it forgets them,
//! and so does a reported change below their folder. The user can stop the counting,
//! which keeps the sizes counted so far and marks the folders left without one.

use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::{Subscription, stream};
use notify_debouncer_full::DebouncedEvent;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};
use tokio::sync::Semaphore;

use crate::dir_size::{MountKind, MountTable, Skips, Total, WalkOptions, calculate_dir_size_with};
use crate::item::DirProgress;
use crate::operation::{Controller, Operation};
use crate::tab::Message;
use crate::{fl, size_label};

/// Most folders one tab counts at once, and most walked at once by all tabs together.
pub(crate) const MAX_JOBS: usize = 2;

/// Most threads that walk one folder for the list, to leave room for browsing.
const MAX_WORKERS: usize = 4;

/// Longest a running total is withheld from the list.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Separate from the slots of the details pane, which must not wait for the list.
static WALK_SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_JOBS)));

static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

/// Outcome of counting one folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderSize {
    /// Bytes of all regular files below the folder.
    Complete(u64),
    /// Parts could not be read; the folder holds at least this much.
    Partial(u64),
    /// Nothing is known about the size.
    Unknown,
    /// A symlink, which is not followed. The list shows it as if not asked for.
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
    /// The user stopped the counting before this folder was done.
    Stopped,
}

impl SizeCell {
    /// The size the folder sorts by, once there is one.
    pub fn bytes(self) -> Option<u64> {
        match self {
            Self::Counted(bytes) | Self::Partial(bytes) => Some(bytes),
            Self::Waiting | Self::Counting(_) | Self::Unknown | Self::Stopped => None,
        }
    }

    /// The text of the cell, with sizes as [`size_label`] writes them.
    pub fn label(self, exact: bool) -> String {
        let size = |bytes| size_label(bytes, exact);
        match self {
            Self::Waiting => fl!("folder-size-waiting"),
            Self::Counting(bytes) => fl!("folder-size-counting", size = size(bytes)),
            Self::Counted(bytes) => size(bytes),
            Self::Partial(bytes) => fl!("folder-size-partial", size = size(bytes)),
            Self::Unknown => fl!("folder-size-unknown"),
            Self::Stopped => fl!("folder-size-stopped"),
        }
    }
}

/// What a row sorts by in the Size column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SizeKey {
    pub is_dir: bool,
    /// `None` for a folder without a size: waiting, being counted, stopped or unknown.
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

/// What may be counted at one location.
#[derive(Debug)]
struct Scope {
    location: PathBuf,
    /// The location is on local storage and outside the trash.
    countable: bool,
    /// Mount points below the location that are not local storage.
    skips: Skips,
}

impl Scope {
    fn new(location: &Path, mounts: &MountTable) -> Self {
        let countable =
            mounts.kind_of(location) == MountKind::Local && !crate::trash::is_trash_path(location);
        Self {
            location: location.to_path_buf(),
            countable,
            skips: mounts.skips_below(location),
        }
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
        // Naming what would be created, rather than `to`, keeps the sizes of its neighbors
        Operation::Extract { paths, to, .. } => inside(paths, to),
        Operation::Copy { .. } | Operation::Move { .. } => {
            unreachable!("copy and move report their changes")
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
        Operation::NewFromTemplate { template, to } => inside(std::slice::from_ref(template), to),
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
    /// A change below the folder was reported since the walk began.
    outdated: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.controller.cancel();
    }
}

/// The folder sizes of one tab's listing: those asked for and those counted.
#[derive(Debug)]
pub(crate) struct FolderSizes {
    pub(crate) slots: Arc<Semaphore>,
    /// Slows walks down so that tests can watch them; zero otherwise.
    pub(crate) throttle: Duration,
    /// Walks started so far.
    pub(crate) walks_started: Arc<AtomicU64>,
    scope: Option<Scope>,
    /// Folders waiting for a walk, with their modification time as listed.
    queued: FxHashMap<PathBuf, Option<SystemTime>>,
    jobs: Vec<Job>,
    /// Size and the folder's own modification time when it was counted.
    results: FxHashMap<PathBuf, (FolderSize, Option<SystemTime>)>,
    /// Folders asked for whose walk the user stopped. None is queued, walked or counted.
    stopped: FxHashSet<PathBuf>,
}

impl Default for FolderSizes {
    fn default() -> Self {
        Self {
            slots: WALK_SLOTS.clone(),
            throttle: Duration::ZERO,
            walks_started: Arc::default(),
            scope: None,
            queued: FxHashMap::default(),
            jobs: Vec::new(),
            results: FxHashMap::default(),
            stopped: FxHashSet::default(),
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
            .get_or_insert_with(|| match MountTable::current() {
                Some(mounts) => Scope::new(location, &mounts),
                None => Scope {
                    location: location.to_path_buf(),
                    countable: false,
                    skips: Skips::default(),
                },
            })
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

    /// Cancels all walks and forgets every size.
    pub fn stop(&mut self) {
        self.cancel();
        self.results.clear();
        self.stopped.clear();
        self.scope = None;
    }

    /// Cancels the walks, running and waiting; counted sizes stay.
    pub fn cancel(&mut self) {
        self.queued.clear();
        self.jobs.clear();
    }

    /// Stops counting at the user's request: counted sizes stay, and the folders
    /// still running or waiting are marked as stopped until they are asked for again.
    pub fn stop_counting(&mut self) {
        let running = self.jobs.iter().map(|job| job.path.clone());
        self.stopped.extend(running);
        self.stopped.extend(self.queued.keys().cloned());
        self.cancel();
    }

    /// Cancels the walks of folders that are no longer shown.
    pub fn retain_walks(&mut self, mut shown: impl FnMut(&Path) -> bool) {
        self.queued.retain(|path, _| shown(path));
        self.jobs.retain(|job| shown(&job.path));
    }

    /// Whether no size has been asked for or counted.
    pub fn is_empty(&self) -> bool {
        !self.is_busy() && self.results.is_empty() && self.stopped.is_empty()
    }

    /// Whether a walk is running or waiting.
    pub fn is_busy(&self) -> bool {
        !self.queued.is_empty() || !self.jobs.is_empty()
    }

    /// Asks for the size of `path` as it is now. A walk already running goes on.
    pub fn request(&mut self, path: &Path, modified: Option<SystemTime>) {
        if !self.jobs.iter().any(|job| job.path == path) {
            self.results.remove(path);
            self.stopped.remove(path);
            self.queued.insert(path.to_path_buf(), modified);
        }
    }

    pub fn is_queued(&self, path: &Path) -> bool {
        self.queued.contains_key(path)
    }

    pub fn free_jobs(&self) -> usize {
        MAX_JOBS.saturating_sub(self.jobs.len())
    }

    /// Starts the walk of a folder that is waiting for one.
    pub fn start(&mut self, path: &Path) {
        let Some((path, modified)) = self.queued.remove_entry(path) else {
            return;
        };
        self.jobs.push(Job {
            id: NEXT_JOB.fetch_add(1, AtomicOrdering::Relaxed),
            path,
            modified,
            controller: Controller::default(),
            progress: DirProgress::default(),
            outdated: false,
        });
    }

    /// Applies a new listing of the same location, given the modification times of
    /// its folders. Sizes of folders that are gone or were modified are forgotten.
    pub fn relist(&mut self, listed: &FxHashMap<&Path, Option<SystemTime>>) {
        self.results
            .retain(|path, &mut (_, counted_at)| listed.get(path.as_path()) == Some(&counted_at));
        // A mark is not a size, so a change of the folder does not take it away
        self.stopped
            .retain(|path| listed.contains_key(path.as_path()));
        self.retain_walks(|path| listed.contains_key(path));
        for (path, modified) in &mut self.queued {
            if let Some(&now) = listed.get(path.as_path()) {
                *modified = now;
            }
        }
        for job in &mut self.jobs {
            if let Some(&now) = listed.get(job.path.as_path()) {
                job.outdated |= job.modified != now;
                job.modified = now;
            }
        }
        self.restart_outdated();
        // Mounts may have changed too
        self.scope = None;
    }

    /// Makes the walks that missed a change wait for a new one.
    pub fn restart_outdated(&mut self) {
        let queued = &mut self.queued;
        self.jobs.retain(|job| {
            if job.outdated {
                queued.insert(job.path.clone(), job.modified);
            }
            !job.outdated
        });
    }

    /// Forgets every size that a change of `changed` affects: that of the path, of the
    /// folders containing it and of everything below it.
    pub fn invalidate(&mut self, changed: &Path) {
        let affected = |path: &Path| path.starts_with(changed) || changed.starts_with(path);
        self.results.retain(|path, _| !affected(path));
        for job in &mut self.jobs {
            job.outdated |= affected(&job.path);
        }
    }

    /// Applies what the file watcher reported.
    pub fn invalidate_events(&mut self, events: &[DebouncedEvent]) {
        for event in events {
            if event.need_rescan() {
                // The watcher lost track of what changed.
                self.results.clear();
                self.jobs.iter_mut().for_each(|job| job.outdated = true);
            } else if !event.kind.is_access() {
                for path in &event.paths {
                    self.invalidate(path);
                }
            }
        }
    }

    /// The cell of a folder whose size was asked for; `None` for any other.
    pub fn cell(&self, path: &Path) -> Option<SizeCell> {
        if let Some(job) = self.jobs.iter().find(|job| job.path == path) {
            return Some(SizeCell::Counting(job.progress.bytes));
        }
        if self.is_queued(path) {
            return Some(SizeCell::Waiting);
        }
        if self.stopped.contains(path) {
            return Some(SizeCell::Stopped);
        }
        match self.results.get(path)?.0 {
            FolderSize::Complete(bytes) => Some(SizeCell::Counted(bytes)),
            FolderSize::Partial(bytes) => Some(SizeCell::Partial(bytes)),
            FolderSize::Unknown => Some(SizeCell::Unknown),
            FolderSize::NotCounted => None,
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
        let job = self.jobs.remove(i);
        self.results.insert(job.path.clone(), (size, job.modified));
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
                #[cfg(test)]
                mounts: None,
                slots: self.slots.clone(),
                throttle: self.throttle,
                started: self.walks_started.clone(),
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
    #[cfg(test)]
    mounts: Option<Arc<MountTable>>,
    slots: Arc<Semaphore>,
    throttle: Duration,
    started: Arc<AtomicU64>,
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
            walk.started.fetch_add(1, AtomicOrdering::SeqCst);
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
        #[cfg(test)]
        mounts: walk.mounts,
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
    use crate::dir_size::mount_kind;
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
        for cell in [
            SizeCell::Waiting,
            SizeCell::Counting(9),
            SizeCell::Unknown,
            SizeCell::Stopped,
        ] {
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

    fn walk_of(path: &Path, mounts: MountTable) -> Walk {
        Walk {
            id: 0,
            path: path.to_path_buf(),
            controller: Controller::default(),
            mounts: Some(Arc::new(mounts)),
            slots: Arc::new(Semaphore::new(1)),
            throttle: Duration::ZERO,
            started: Arc::default(),
        }
    }

    async fn counted(path: &Path, mounts: MountTable) -> FolderSize {
        count(walk_of(path, mounts), |_| true)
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
        let whole = counted(&root.join("whole"), MountTable::default()).await;
        let partial = counted(&root.join("partial"), MountTable::default()).await;
        let locked = counted(&root.join("locked"), MountTable::default()).await;
        let link = counted(&root.join("link"), MountTable::default()).await;
        let missing = counted(&root.join("missing"), MountTable::default()).await;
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
    async fn both_counts_obey_mount_boundaries() -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir()?;
        let root = dir
            .path()
            .canonicalize()?
            .join(std::ffi::OsStr::from_bytes(b"parent \xff"));
        fs::create_dir(&root)?;
        for (folder, bytes) in [
            ("Team Share\\040", 5000),
            ("auto\tmount", 4000),
            ("virtual\nmount", 3000),
            ("local", 2000),
        ] {
            fs::create_dir(root.join(folder))?;
            fs::write(root.join(folder).join("file"), vec![0; bytes])?;
        }
        fs::write(root.join("own"), [0; 10])?;
        let mounts = |entries: &[(&str, &str)]| {
            // An unrelated non-UTF-8 mount must not prevent any other count.
            let mut table = b"9 1 0:9 / /outside-\xff rw - nfs4 host:/ rw\n".to_vec();
            for (index, (name, kind)) in entries.iter().enumerate() {
                table.extend(format!("{} 1 0:10 / ", index + 10).bytes());
                for byte in root.join(name).as_os_str().as_bytes() {
                    match byte {
                        b' ' => table.extend(b"\\040"),
                        b'\t' => table.extend(b"\\011"),
                        b'\n' => table.extend(b"\\012"),
                        b'\\' => table.extend(b"\\134"),
                        byte => table.push(*byte),
                    }
                }
                table.extend(format!(" rw shared:2 - {kind} none rw\n").bytes());
            }
            MountTable::from_mountinfo(&table).expect("Linux mount table")
        };
        let cases = [
            (root.clone(), vec![], 14010, 5, false),
            (
                root.clone(),
                vec![("virtual\nmount", "proc"), ("local", "ext4")],
                11010,
                4,
                false,
            ),
            (
                root.clone(),
                vec![
                    ("Team Share\\040", "nfs4"),
                    ("virtual\nmount", "proc"),
                    ("local", "ext4"),
                ],
                6010,
                3,
                true,
            ),
            (
                root.clone(),
                vec![
                    ("auto\tmount", "autofs"),
                    ("virtual\nmount", "proc"),
                    ("local", "ext4"),
                ],
                7010,
                3,
                true,
            ),
            (
                root.clone(),
                vec![
                    ("Team Share\\040", "nfs4"),
                    ("auto\tmount", "autofs"),
                    ("virtual\nmount", "proc"),
                    ("local", "ext4"),
                ],
                2010,
                2,
                true,
            ),
            (
                root.join("Team Share\\040"),
                vec![("Team Share\\040", "nfs4")],
                5000,
                1,
                false,
            ),
        ];
        for (path, entries, bytes, files, incomplete) in cases {
            let total = calculate_dir_size_with(
                &path,
                Controller::default(),
                Duration::ZERO,
                WalkOptions {
                    mounts: Some(Arc::new(mounts(&entries))),
                    ..WalkOptions::default()
                },
                |_| true,
                &Arc::new(Semaphore::new(1)),
            )
            .await
            .expect("details count");
            assert_eq!(
                total,
                Total {
                    progress: DirProgress { bytes, files },
                    incomplete
                }
            );
            assert_eq!(
                counted(&path, mounts(&entries)).await,
                FolderSize::from(total)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn listable_folder_with_only_links_keeps_an_exact_count() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let locked = root.join("list-only");
        fs::create_dir(&locked)?;
        fs::write(root.join("own"), [0; 13])?;
        symlink("../own", locked.join("link"))?;
        symlink("missing", locked.join("dangling"))?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o400))?;

        // A directory listing can supply symlink types without search permission.
        let details = crate::dir_size::calculate_dir_size(
            &root,
            Controller::default(),
            Duration::ZERO,
            |_| true,
        )
        .await;
        let list = counted(&root, MountTable::default()).await;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700))?;

        assert_eq!(
            details.expect("details count"),
            Total {
                progress: DirProgress {
                    bytes: 13,
                    files: 1
                },
                incomplete: false,
            }
        );
        assert_eq!(list, FolderSize::Complete(13));
        Ok(())
    }

    /// Sizes of one listing with each of `paths` counted as `modified`.
    fn counted_sizes<P: AsRef<Path>>(paths: &[P], modified: Option<SystemTime>) -> FolderSizes {
        let mut sizes = FolderSizes::default();
        for path in paths {
            sizes.request(path.as_ref(), modified);
            sizes.start(path.as_ref());
            let id = sizes.jobs.last().expect("started").id;
            sizes.counted(id, FolderSize::Complete(1));
        }
        sizes
    }

    #[test]
    fn stopping_keeps_counted_sizes_and_marks_the_rest() {
        let then = Some(SystemTime::UNIX_EPOCH);
        let now = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        let [done, running, outdated, waiting] =
            ["/done", "/running", "/outdated", "/waiting"].map(Path::new);
        let mut sizes = counted_sizes(&[done], then);
        for path in [running, outdated, waiting] {
            sizes.request(path, then);
        }
        sizes.start(running);
        sizes.start(outdated);
        sizes.invalidate(outdated);
        let late = sizes.counting();

        sizes.stop_counting();

        let unfinished = [running, outdated, waiting];
        let assert_marked = |sizes: &FolderSizes| {
            for path in unfinished {
                assert_eq!(sizes.cell(path), Some(SizeCell::Stopped), "{path:?}");
            }
        };
        assert!(!sizes.is_busy());
        assert!(!sizes.is_empty());
        assert_eq!(sizes.cell(done), Some(SizeCell::Counted(1)));
        assert_marked(&sizes);

        // What was already on its way changes nothing, and nothing starts over
        for (id, _) in late {
            sizes.progress(id, DirProgress { bytes: 9, files: 1 });
            sizes.counted(id, FolderSize::Complete(9));
        }
        sizes.restart_outdated();
        assert!(!sizes.is_busy());
        assert_marked(&sizes);

        // A change takes a size away but not a mark
        sizes.invalidate(running);
        sizes.relist(&FxHashMap::from_iter([
            (done, then),
            (running, now),
            (outdated, then),
            (waiting, then),
        ]));
        assert_eq!(sizes.cell(done), Some(SizeCell::Counted(1)));
        assert_marked(&sizes);

        // Asking again counts again, and a folder that is gone loses its mark
        sizes.request(running, now);
        assert_eq!(sizes.cell(running), Some(SizeCell::Waiting));
        sizes.relist(&FxHashMap::from_iter([(done, then), (running, now)]));
        assert_eq!(sizes.cell(outdated), None);
        assert_eq!(sizes.cell(waiting), None);
        sizes.stop();
        assert!(sizes.is_empty());
    }

    #[test]
    fn invalidation_drops_the_folder_its_parents_and_its_contents() {
        let paths = ["/a", "/a/b", "/a/b/c", "/a/b-sibling", "/a/z", "/other"];
        let mut sizes = counted_sizes(&paths, None);
        // Walks under way: one above the change and one unrelated.
        for path in ["/", "/elsewhere"] {
            sizes.request(Path::new(path), None);
            sizes.start(Path::new(path));
        }
        let outdated = sizes.counting()[0].0;

        sizes.invalidate(Path::new("/a/b"));

        let kept: Vec<_> = paths
            .iter()
            .filter(|path| sizes.cell(Path::new(path)).is_some())
            .collect();
        assert_eq!(kept, [&"/a/b-sibling", &"/a/z", &"/other"]);

        // Only the walk that missed the change waits for another one
        sizes.restart_outdated();
        assert_eq!(sizes.cell(Path::new("/")), Some(SizeCell::Waiting));
        assert_eq!(sizes.counting().len(), 1);
        sizes.counted(outdated, FolderSize::Complete(2));
        assert_eq!(sizes.cell(Path::new("/")), Some(SizeCell::Waiting));
    }

    #[test]
    fn a_new_listing_keeps_only_the_sizes_of_unchanged_folders() {
        let then = Some(SystemTime::UNIX_EPOCH);
        let now = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        let [same, modified, gone] = ["/same", "/modified", "/gone"].map(Path::new);
        let mut sizes = counted_sizes(&[same, modified, gone], then);

        sizes.relist(&FxHashMap::from_iter([(same, then), (modified, now)]));

        assert_eq!(sizes.cell(same), Some(SizeCell::Counted(1)));
        assert_eq!(sizes.cell(modified), None);
        assert_eq!(sizes.cell(gone), None);
        assert!(!sizes.is_busy(), "nothing is counted without being asked");
    }

    #[test]
    fn file_watcher_events_invalidate_the_folders_above_the_change() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let changed = root.join("changed");
        let deep = changed.join("deeper");
        let untouched = root.join("untouched");
        fs::create_dir_all(&deep)?;
        fs::create_dir(&untouched)?;
        let mut sizes = counted_sizes(&[&changed, &untouched], None);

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
        sizes.invalidate_events(&events);

        assert_eq!(sizes.cell(&changed), None);
        assert_eq!(sizes.cell(&untouched), Some(SizeCell::Counted(1)));
        Ok(())
    }
}
