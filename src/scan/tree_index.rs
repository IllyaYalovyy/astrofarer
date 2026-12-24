//! The names of everything below a folder, listed once in the background and
//! searched from memory, so that each further letter of a search term costs no
//! listing of the folder, which on a network drive takes minutes.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "gvfs")]
use crate::item::GvfsInfo;
use crate::item::{FsKind, SearchItem};

/// Folders listed at the same time.
const WALKERS: usize = 4;
/// How long a finished index answers further terms. Later ones list the folders again.
const FRESH: Duration = Duration::from_secs(60);
/// How often waiting for more folders checks whether the search was cancelled.
const POLL: Duration = Duration::from_millis(50);
/// Names kept after their searches ended, over all folders.
const MAX_RETAINED_NAMES: usize = 250_000;

/// Indexes of earlier searches, the latest last. A new search of the same folder shows
/// what it still finds of their entries while it lists the folder again.
static RETAINED: Mutex<Vec<Arc<Walk>>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The entries of one folder. The names are kept in one string, as an index may hold
/// millions of them.
pub(super) struct IndexedFolder {
    path: PathBuf,
    names: String,
    /// Where each name ends in `names`.
    ends: Vec<usize>,
    /// What the server of a gvfs mount told about each entry; empty for other folders,
    /// whose entries the kernel describes when asked.
    #[cfg(feature = "gvfs")]
    infos: Vec<GvfsInfo>,
}

impl IndexedFolder {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            names: String::new(),
            ends: Vec::new(),
            #[cfg(feature = "gvfs")]
            infos: Vec::new(),
        }
    }

    fn push(&mut self, name: &str) {
        self.names.push_str(name);
        self.ends.push(self.names.len());
    }

    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    /// The names with their positions.
    pub(super) fn names(&self) -> impl Iterator<Item = (usize, &str)> {
        let starts = std::iter::once(0).chain(self.ends.iter().copied());
        starts
            .zip(&self.ends)
            .map(|(start, &end)| &self.names[start..end])
            .enumerate()
    }

    fn name(&self, position: usize) -> &str {
        let start = position.checked_sub(1).map_or(0, |last| self.ends[last]);
        &self.names[start..self.ends[position]]
    }

    pub(super) fn path_of(&self, position: usize) -> PathBuf {
        #[cfg(feature = "gvfs")]
        if let Some(info) = self.infos.get(position) {
            return self.path.join(&info.name);
        }
        self.path.join(self.name(position))
    }

    /// The entry at `position`, or `None` if it is gone. With `again`, a server is asked
    /// about it although it was when the folder was listed.
    pub(super) fn entry(&self, position: usize, again: bool) -> Option<SearchItem> {
        let path = self.path_of(position);
        #[cfg(feature = "gvfs")]
        if let Some(info) = self.infos.get(position) {
            let info = if again {
                super::path::query_gvfs(&path)?
            } else {
                info.clone()
            };
            return Some(SearchItem::Gvfs(path, info));
        }
        #[cfg(not(feature = "gvfs"))]
        let _ = again;
        match fs::symlink_metadata(&path) {
            Ok(metadata) => Some(SearchItem::Path(
                path,
                self.name(position).to_owned(),
                metadata,
            )),
            Err(err) => {
                log::debug!("failed to read metadata of {}: {err}", path.display());
                None
            }
        }
    }
}

/// How the folders are listed.
#[derive(Clone, Copy)]
enum Source {
    /// Through the kernel, staying on the device of the searched folder.
    Files { device: u64 },
    /// Through GIO, which tells the details of all entries of a folder in one answer. Its
    /// FUSE mount would ask the server again for each entry.
    #[cfg(feature = "gvfs")]
    Gvfs,
}

#[derive(Default)]
struct WalkState {
    folders: Vec<Arc<IndexedFolder>>,
    /// Folders still to be listed, nearest first.
    queue: VecDeque<PathBuf>,
    /// Folders being listed now.
    listing: usize,
    names: usize,
    finished: Option<Instant>,
}

/// The listing of a folder and everything below it.
struct Walk {
    root: PathBuf,
    show_hidden: bool,
    started: Instant,
    state: Mutex<WalkState>,
    /// Signalled when folders were listed or queued, and when the walk ends.
    changed: Condvar,
    stopped: AtomicBool,
    #[cfg(feature = "gvfs")]
    cancellable: gio::Cancellable,
}

impl Walk {
    /// Lists the whole tree and returns when that is done or stopped.
    fn run(&self) {
        /// Lets searches end even if listing panicked.
        struct Finish<'a>(&'a Walk);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                lock(&self.0.state).finished = Some(Instant::now());
                self.0.changed.notify_all();
            }
        }
        let _finish = Finish(self);

        let metadata = match fs::metadata(&self.root) {
            Ok(metadata) => metadata,
            Err(err) => {
                log::warn!("failed to search {}: {err}", self.root.display());
                return;
            }
        };
        let source = match FsKind::new(&metadata) {
            #[cfg(feature = "gvfs")]
            FsKind::Gvfs => Source::Gvfs,
            _ => Source::Files {
                device: metadata.dev(),
            },
        };
        self.add_root();
        thread::scope(|scope| {
            for _ in 1..WALKERS {
                scope.spawn(|| self.list_folders(source));
            }
            self.list_folders(source);
        });
        let state = lock(&self.state);
        log::info!(
            "indexed {} names in {} folders of {} in {:?}{}",
            state.names,
            state.folders.len(),
            self.root.display(),
            self.started.elapsed(),
            if self.stopped.load(Ordering::Relaxed) {
                " (stopped)"
            } else {
                ""
            }
        );
    }

    /// The searched folder is an entry too, and the first to be listed.
    fn add_root(&self) {
        let mut state = lock(&self.state);
        if let (Some(parent), Some(name)) = (
            self.root.parent(),
            self.root.file_name().and_then(|name| name.to_str()),
        ) {
            let mut folder = IndexedFolder::new(parent.to_path_buf());
            folder.push(name);
            state.names += 1;
            state.folders.push(Arc::new(folder));
        }
        state.queue.push_back(self.root.clone());
    }

    /// Lists queued folders until none is left.
    fn list_folders(&self, source: Source) {
        /// Counts a folder as listed even if that panicked, as the others wait for it.
        struct Listed<'a>(&'a Walk);
        impl Drop for Listed<'_> {
            fn drop(&mut self) {
                lock(&self.0.state).listing -= 1;
                self.0.changed.notify_all();
            }
        }
        while let Some(path) = self.next_queued() {
            let _listed = Listed(self);
            let is_root = path == self.root;
            let (folder, subfolders) = match source {
                Source::Files { device } => {
                    let same_device =
                        || fs::symlink_metadata(&path).is_ok_and(|found| found.dev() == device);
                    if !is_root && !same_device() {
                        continue;
                    }
                    self.list_files(path)
                }
                #[cfg(feature = "gvfs")]
                Source::Gvfs => self.list_gvfs(path),
            };
            let mut state = lock(&self.state);
            state.names += folder.len();
            state.folders.push(Arc::new(folder));
            state.queue.extend(subfolders);
        }
    }

    /// The next folder to list, waiting for those being listed to add theirs.
    fn next_queued(&self) -> Option<PathBuf> {
        let mut state = lock(&self.state);
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(path) = state.queue.pop_front() {
                state.listing += 1;
                return Some(path);
            }
            if state.listing == 0 {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn list_files(&self, path: PathBuf) -> (IndexedFolder, Vec<PathBuf>) {
        let mut folder = IndexedFolder::new(path);
        let mut subfolders = Vec::new();
        let entries = match fs::read_dir(&folder.path) {
            Ok(entries) => entries,
            Err(err) => {
                log::debug!("failed to list {}: {err}", folder.path.display());
                return (folder, subfolders);
            }
        };
        for entry in entries.flatten() {
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| self.lists(name)) else {
                continue;
            };
            folder.push(name);
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                subfolders.push(entry.path());
            }
        }
        (folder, subfolders)
    }

    #[cfg(feature = "gvfs")]
    fn list_gvfs(&self, path: PathBuf) -> (IndexedFolder, Vec<PathBuf>) {
        let mut folder = IndexedFolder::new(path);
        let mut subfolders = Vec::new();
        let entries = match super::path::list_gvfs(&folder.path, Some(&self.cancellable)) {
            Ok(entries) => entries,
            Err(err) => {
                log::debug!("failed to list {}: {err}", folder.path.display());
                return (folder, subfolders);
            }
        };
        for info in entries.flatten().map(GvfsInfo::from) {
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            if !self.lists(&info.name) {
                continue;
            }
            // A linked folder may contain the link.
            if info.is_dir && !info.is_symlink {
                subfolders.push(folder.path.join(&info.name));
            }
            // Some servers name files by number and show another name.
            folder.push(&info.display_name);
            folder.infos.push(info);
        }
        (folder, subfolders)
    }

    fn lists(&self, name: &str) -> bool {
        self.show_hidden || !name.starts_with('.')
    }

    /// The folder listed as number `position`, waiting for it while the walk goes on.
    /// `None` after the last one and once `cancelled`.
    fn folder(&self, position: usize, cancelled: &AtomicBool) -> Option<Arc<IndexedFolder>> {
        let mut state = lock(&self.state);
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(folder) = state.folders.get(position) {
                return Some(folder.clone());
            }
            if state.finished.is_some() {
                return None;
            }
            state = self
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn is_of(&self, root: &Path, show_hidden: bool) -> bool {
        self.show_hidden == show_hidden && self.root == root
    }
}

/// An index of the names below a folder, which searches can use while it is still being
/// filled. Dropping it stops that.
pub struct TreeIndex {
    walk: Arc<Walk>,
    /// What an earlier search of the folder had listed.
    earlier: Option<Arc<Walk>>,
}

impl TreeIndex {
    /// Starts listing `root` and everything below it in the background, without following
    /// links or entering other filesystems.
    pub fn open(root: &Path, show_hidden: bool) -> Self {
        let walk = Arc::new(Walk {
            root: root.to_path_buf(),
            show_hidden,
            started: Instant::now(),
            state: Mutex::default(),
            changed: Condvar::new(),
            stopped: AtomicBool::new(false),
            #[cfg(feature = "gvfs")]
            cancellable: gio::Cancellable::new(),
        });
        // Not a task of the runtime, which would wait at exit for a server that is gone.
        let running = walk.clone();
        if let Err(err) = thread::Builder::new()
            .name("search-index".into())
            .spawn(move || running.run())
        {
            log::warn!("failed to search {}: {err}", root.display());
            lock(&walk.state).finished = Some(Instant::now());
        }
        let earlier = lock(&RETAINED)
            .iter()
            .find(|walk| walk.is_of(root, show_hidden))
            .cloned();
        Self { walk, earlier }
    }

    /// Whether the index can answer another term for this folder. It cannot once it is so
    /// old that the folder may have changed.
    pub fn serves(&self, root: &Path, show_hidden: bool) -> bool {
        self.walk.is_of(root, show_hidden)
            && lock(&self.walk.state)
                .finished
                .is_none_or(|finished| finished.elapsed() < FRESH)
    }

    /// Stops listing folders and leaves what is known to the next index of this folder.
    pub fn retire(&self) {
        self.walk.stopped.store(true, Ordering::Relaxed);
        #[cfg(feature = "gvfs")]
        gio::prelude::CancellableExt::cancel(&self.walk.cancellable);
        self.walk.changed.notify_all();
        retain(&self.walk);
    }

    /// The folder listed as number `position`; see [`Walk::folder`].
    pub(super) fn folder(
        &self,
        position: usize,
        cancelled: &AtomicBool,
    ) -> Option<Arc<IndexedFolder>> {
        self.walk.folder(position, cancelled)
    }

    /// The entries an earlier search listed whose name `matches`, as their folder and
    /// position in it. They may have changed or be gone.
    pub(super) fn earlier_entries(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> impl Iterator<Item = (Arc<IndexedFolder>, usize)> {
        let folders = self
            .earlier
            .as_ref()
            .map(|walk| lock(&walk.state).folders.clone())
            .unwrap_or_default();
        folders.into_iter().flat_map(move |folder| {
            let positions: Vec<_> = folder
                .names()
                .filter(|(_, name)| matches(name))
                .map(|(position, _)| position)
                .collect();
            positions
                .into_iter()
                .map(move |position| (folder.clone(), position))
        })
    }
}

impl std::fmt::Debug for TreeIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeIndex")
            .field("root", &self.walk.root)
            .finish_non_exhaustive()
    }
}

impl Drop for TreeIndex {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Keeps `walk` for the next search of its folder, dropping the oldest if there are too
/// many names. A walk that was stopped early does not replace one that knows more.
fn retain(walk: &Arc<Walk>) {
    let names = |walk: &Walk| lock(&walk.state).names;
    let kept = names(walk);
    if kept > MAX_RETAINED_NAMES {
        return;
    }
    let mut retained = lock(&RETAINED);
    if let Some(position) = retained
        .iter()
        .position(|old| old.is_of(&walk.root, walk.show_hidden))
    {
        let complete = {
            let state = lock(&walk.state);
            state.finished.is_some() && state.queue.is_empty()
        };
        let old = &retained[position];
        if old.started > walk.started || (!complete && names(old) > kept) {
            return;
        }
        retained.remove(position);
    }
    retained.push(walk.clone());
    let mut total: usize = retained.iter().map(|walk| names(walk)).sum();
    while total > MAX_RETAINED_NAMES {
        total -= names(&retained.remove(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn put(root: &Path, names: &[&str]) {
        for name in names {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "text").unwrap();
        }
    }

    /// All paths in `tree` relative to `root`, waiting until it is complete.
    fn listed(tree: &TreeIndex, root: &Path) -> Vec<String> {
        let cancelled = AtomicBool::new(false);
        let mut paths = Vec::new();
        for position in 0.. {
            let Some(folder) = tree.folder(position, &cancelled) else {
                break;
            };
            for (position, _) in folder.names() {
                let item = folder.entry(position, false).expect("it exists");
                let path = item.path().unwrap().strip_prefix(root).unwrap();
                paths.push(path.display().to_string());
            }
        }
        paths.sort();
        paths
    }

    #[test]
    fn lists_every_visible_entry_once_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(
            root,
            &["a.txt", "deep/er/b.txt", ".hidden/c.txt", "deep/.d"],
        );
        symlink(root, root.join("deep/loop")).unwrap();
        let visible = ["", "a.txt", "deep", "deep/er", "deep/er/b.txt", "deep/loop"];
        assert_eq!(listed(&TreeIndex::open(root, false), root), visible);

        let mut all = visible.map(String::from).to_vec();
        all.extend([".hidden", ".hidden/c.txt", "deep/.d"].map(String::from));
        all.sort();
        assert_eq!(listed(&TreeIndex::open(root, true), root), all);
    }

    #[cfg(feature = "gvfs")]
    #[test]
    fn a_listing_through_gio_describes_its_entries_and_enters_no_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, &["a.txt", ".hidden.txt", "deep/b.txt"]);
        symlink(root, root.join("loop")).unwrap();
        let tree = TreeIndex::open(root, false);
        let (folder, subfolders) = tree.walk.list_gvfs(root.to_path_buf());
        assert_eq!(subfolders, [root.join("deep")]);
        let mut names: Vec<_> = folder.names().map(|(_, name)| name).collect();
        names.sort_unstable();
        assert_eq!(names, ["a.txt", "deep", "loop"]);

        let (position, _) = folder.names().find(|(_, name)| *name == "a.txt").unwrap();
        fs::remove_file(root.join("a.txt")).unwrap();
        let Some(SearchItem::Gvfs(path, info)) = folder.entry(position, false) else {
            panic!("not described by its listing");
        };
        assert_eq!((path, info.size()), (root.join("a.txt"), 4));
        assert!(folder.entry(position, true).is_none(), "it is gone");
    }

    #[test]
    fn a_missing_folder_ends_the_search() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        assert!(listed(&TreeIndex::open(&gone, false), &gone).is_empty());
    }

    #[test]
    fn waiting_for_more_folders_ends_when_cancelled() {
        // A walk that never lists anything, as on a server that does not answer
        let walk = Walk {
            root: PathBuf::from("/"),
            show_hidden: false,
            started: Instant::now(),
            state: Mutex::default(),
            changed: Condvar::new(),
            stopped: AtomicBool::new(false),
            #[cfg(feature = "gvfs")]
            cancellable: gio::Cancellable::new(),
        };
        let cancelled = AtomicBool::new(false);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| walk.folder(0, &cancelled).is_none());
            thread::sleep(Duration::from_millis(20));
            assert!(!waiting.is_finished());
            cancelled.store(true, Ordering::Relaxed);
            assert!(waiting.join().unwrap());
        });
    }

    #[test]
    fn a_later_index_knows_what_the_earlier_one_listed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, &["a.txt"]);
        let first = TreeIndex::open(root, false);
        assert_eq!(first.earlier_entries(|_| true).count(), 0);
        listed(&first, root);
        assert!(first.serves(root, false));
        assert!(!first.serves(root, true));
        assert!(!first.serves(&root.join("deep"), false));
        drop(first);

        let second = TreeIndex::open(root, false);
        let known: Vec<_> = second.earlier_entries(|name| name == "a.txt").collect();
        let [(folder, position)] = &known[..] else {
            panic!("{} entries", known.len());
        };
        assert_eq!(folder.path_of(*position), root.join("a.txt"));

        // What was removed since is known to be gone when it is looked up
        assert!(folder.entry(*position, true).is_some());
        fs::remove_file(root.join("a.txt")).unwrap();
        assert!(folder.entry(*position, true).is_none());
        let hidden_too = TreeIndex::open(root, true);
        assert_eq!(hidden_too.earlier_entries(|_| true).count(), 0);
    }
}
