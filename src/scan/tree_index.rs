//! The names of everything below a folder, listed once in the background and
//! searched from memory, so that each further letter of a search term costs no
//! listing of the folder, which on a network drive takes minutes.
//!
//! The memory for this is limited. Folders that do not fit are left to each search,
//! which lists them without keeping them.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "gvfs")]
use crate::item::GvfsInfo;
use crate::item::{FsKind, SearchItem};
use crate::scan::index_memory::{IndexMemory, Reserved, SHARED};

/// Folders listed at the same time.
const WALKERS: usize = 4;
/// How long a finished index answers further terms. Later ones list the folders again.
const FRESH: Duration = Duration::from_secs(60);
/// How often waiting for more folders checks whether the search was cancelled.
pub(super) const POLL: Duration = Duration::from_millis(50);
/// Names in one part of a folder. Memory is reserved for a part once it is listed, so
/// this bounds what a folder of any size takes beyond the limit.
const PART_NAMES: usize = 4096;
/// What an allocation takes beyond its size, by glibc's 16 bytes of header and rounding.
const ALLOCATION: usize = 16;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes taken by `path` in a queue.
fn path_bytes(path: &Path) -> usize {
    // The queue may have grown to double its need
    2 * size_of::<PathBuf>() + path.as_os_str().len() + ALLOCATION
}

/// The entries of a folder, or of a part of a large one. The names are kept in one buffer,
/// as an index may hold millions of them, with the bytes the folder has for them.
pub(super) struct IndexedFolder {
    path: PathBuf,
    names: Vec<u8>,
    /// Where each name ends in `names`.
    ends: Vec<u32>,
    /// What the server of a gvfs mount told about each entry; empty for other folders,
    /// whose entries the kernel describes when asked.
    #[cfg(feature = "gvfs")]
    infos: Vec<GvfsInfo>,
    /// Memory of the index for this, or `None` if it is not kept.
    reserved: Option<Reserved>,
}

impl IndexedFolder {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            names: Vec::new(),
            ends: Vec::new(),
            #[cfg(feature = "gvfs")]
            infos: Vec::new(),
            reserved: None,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn push(&mut self, name: &[u8]) {
        self.names.extend_from_slice(name);
        self.ends.push(self.names.len() as u32);
    }

    /// Bytes taken in an index, once shrunk to them.
    fn bytes(&self) -> usize {
        // Counted by its owner twice, also in a list that may have grown to double its need
        let handle = 2 * size_of::<usize>() + 2 * size_of::<Arc<Self>>();
        let bytes = size_of::<Self>()
            + handle
            + self.path.capacity()
            + self.names.capacity()
            + self.ends.capacity() * size_of::<u32>()
            + 4 * ALLOCATION;
        #[cfg(feature = "gvfs")]
        let bytes = bytes
            + self.infos.capacity() * size_of::<GvfsInfo>()
            + self
                .infos
                .iter()
                .map(|info| info.text_bytes() + 3 * ALLOCATION)
                .sum::<usize>();
        bytes
    }

    fn shrink(&mut self) {
        self.path.shrink_to_fit();
        self.names.shrink_to_fit();
        self.ends.shrink_to_fit();
        #[cfg(feature = "gvfs")]
        self.infos.shrink_to_fit();
    }

    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    /// The names as shown to people, with their positions.
    pub(super) fn names(&self) -> impl Iterator<Item = (usize, Cow<'_, str>)> {
        (0..self.len()).map(|position| (position, self.name(position)))
    }

    fn name(&self, position: usize) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name_bytes(position))
    }

    fn name_bytes(&self, position: usize) -> &[u8] {
        let start = position.checked_sub(1).map_or(0, |last| self.ends[last]);
        &self.names[start as usize..self.ends[position] as usize]
    }

    pub(super) fn path_of(&self, position: usize) -> PathBuf {
        #[cfg(feature = "gvfs")]
        if let Some(info) = self.infos.get(position) {
            return self.path.join(&info.name);
        }
        self.path.join(OsStr::from_bytes(self.name_bytes(position)))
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
                self.name(position).into_owned(),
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

/// Collects the entries of a folder and passes them on in parts of limited size.
struct Parts<'a> {
    part: IndexedFolder,
    subfolders: Vec<PathBuf>,
    each: &'a mut dyn FnMut(IndexedFolder, Vec<PathBuf>) -> bool,
}

impl Parts<'_> {
    /// Passes on the part so far. Returns `false` if no more is wanted.
    fn flush(&mut self) -> bool {
        let next = IndexedFolder::new(self.part.path.clone());
        let part = std::mem::replace(&mut self.part, next);
        (self.each)(part, std::mem::take(&mut self.subfolders))
    }

    fn flush_if_full(&mut self) -> bool {
        self.part.len() < PART_NAMES || self.flush()
    }
}

struct WalkState {
    folders: Vec<Arc<IndexedFolder>>,
    /// Folders still to be listed, nearest first. Those left when the memory is used up
    /// are listed by each search.
    queue: VecDeque<PathBuf>,
    /// Memory of `queue`.
    queue_memory: Option<Reserved>,
    /// Folders being listed now.
    listing: usize,
    names: usize,
    /// The memory was used up.
    full: bool,
    finished: Option<Instant>,
}

/// The listing of a folder and everything below it.
pub(super) struct Walk {
    root: PathBuf,
    show_hidden: bool,
    /// How to list the folders, known once the walk began.
    source: OnceLock<Source>,
    started: Instant,
    memory: &'static IndexMemory,
    state: Mutex<WalkState>,
    /// Signalled when folders were listed or queued, and when the walk ends.
    changed: Condvar,
    stopped: AtomicBool,
    #[cfg(feature = "gvfs")]
    cancellable: gio::Cancellable,
}

impl Walk {
    fn new(root: &Path, show_hidden: bool, memory: &'static IndexMemory) -> Self {
        Self {
            root: root.to_path_buf(),
            show_hidden,
            source: OnceLock::new(),
            started: Instant::now(),
            memory,
            state: Mutex::new(WalkState {
                folders: Vec::new(),
                queue: VecDeque::new(),
                queue_memory: None,
                listing: 0,
                names: 0,
                full: false,
                finished: None,
            }),
            changed: Condvar::new(),
            stopped: AtomicBool::new(false),
            #[cfg(feature = "gvfs")]
            cancellable: gio::Cancellable::new(),
        }
    }

    /// Lists the whole tree and returns when that is done, stopped or the memory is used up.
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
        self.source.get_or_init(|| match FsKind::new(&metadata) {
            #[cfg(feature = "gvfs")]
            FsKind::Gvfs => Source::Gvfs,
            _ => Source::Files {
                device: metadata.dev(),
            },
        });
        lock(&self.state).queue.push_back(self.root.clone());
        thread::scope(|scope| {
            for _ in 1..WALKERS {
                scope.spawn(|| self.fill());
            }
            self.fill();
        });
        let state = lock(&self.state);
        log::info!(
            "indexed {} names in {} folders of {} in {:?}{}; indexes use {} KiB",
            state.names,
            state.folders.len(),
            self.root.display(),
            self.started.elapsed(),
            if self.stopped.load(Ordering::Relaxed) {
                " (stopped)"
            } else if state.full {
                " (memory used up)"
            } else {
                ""
            },
            self.memory.used() >> 10,
        );
    }

    /// Keeps the listings of queued folders until none is left or the memory is used up.
    fn fill(&self) {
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
            let mut parts = Vec::new();
            let mut subfolders = Vec::new();
            let mut subfolder_memory = None;
            let mut fits = true;
            self.list(&path, &self.stopped, &mut |mut part, found| {
                part.shrink();
                let queued: usize = found.iter().map(|path| path_bytes(path)).sum();
                part.reserved = self.memory.reserve(part.bytes());
                let queued = self.memory.reserve(queued);
                fits = part.reserved.is_some() && queued.is_some();
                if fits {
                    parts.push(Arc::new(part));
                    subfolders.extend(found);
                    absorb(&mut subfolder_memory, queued);
                }
                fits
            });

            let mut state = lock(&self.state);
            if fits {
                state.names += parts.iter().map(|part| part.len()).sum::<usize>();
                state.folders.extend(parts);
                state.queue.extend(subfolders);
                absorb(&mut state.queue_memory, subfolder_memory);
            } else {
                // Searches list the whole folder, so none of its entries is found twice
                state.queue.push_back(path);
                state.full = true;
            }
        }
    }

    /// The next folder to keep, waiting for those being listed to add theirs.
    fn next_queued(&self) -> Option<PathBuf> {
        let mut state = lock(&self.state);
        loop {
            if state.full || self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(path) = state.queue.pop_front() {
                state.listing += 1;
                if let Some(memory) = &mut state.queue_memory {
                    memory.release(path_bytes(&path));
                }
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

    /// Lists the folder `path`, passing its entries and the folders to descend into to `each`
    /// in parts, until that returns `false` or `stopped`.
    fn list(
        &self,
        path: &Path,
        stopped: &AtomicBool,
        each: &mut dyn FnMut(IndexedFolder, Vec<PathBuf>) -> bool,
    ) {
        let mut parts = Parts {
            part: IndexedFolder::new(path.to_path_buf()),
            subfolders: Vec::new(),
            each,
        };
        let complete = match self.source.get() {
            Some(&Source::Files { device }) => {
                let same_device =
                    || fs::symlink_metadata(path).is_ok_and(|found| found.dev() == device);
                if path != self.root && !same_device() {
                    return;
                }
                self.list_files(stopped, &mut parts)
            }
            #[cfg(feature = "gvfs")]
            Some(Source::Gvfs) => self.list_gvfs(stopped, &mut parts),
            None => return,
        };
        if complete {
            parts.flush();
        }
    }

    /// Adds the entries of a folder to `parts`. Returns `false` if that was ended early.
    fn list_files(&self, stopped: &AtomicBool, parts: &mut Parts<'_>) -> bool {
        let entries = match fs::read_dir(&parts.part.path) {
            Ok(entries) => entries,
            Err(err) => {
                log::debug!("failed to list {}: {err}", parts.part.path.display());
                return true;
            }
        };
        for entry in entries.flatten() {
            if stopped.load(Ordering::Relaxed) {
                return false;
            }
            let name = entry.file_name();
            if !self.lists(name.as_bytes()) {
                continue;
            }
            parts.part.push(name.as_bytes());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                parts.subfolders.push(entry.path());
            }
            if !parts.flush_if_full() {
                return false;
            }
        }
        true
    }

    /// Like [`Self::list_files`], for a folder of a gvfs mount.
    #[cfg(feature = "gvfs")]
    fn list_gvfs(&self, stopped: &AtomicBool, parts: &mut Parts<'_>) -> bool {
        let entries = match super::path::list_gvfs(&parts.part.path, Some(&self.cancellable)) {
            Ok(entries) => entries,
            Err(err) => {
                log::debug!("failed to list {}: {err}", parts.part.path.display());
                return true;
            }
        };
        for info in entries.flatten().map(GvfsInfo::from) {
            if stopped.load(Ordering::Relaxed) {
                return false;
            }
            if !self.lists(info.name.as_bytes()) {
                continue;
            }
            // A linked folder may contain the link.
            if info.is_dir && !info.is_symlink {
                parts.subfolders.push(parts.part.path.join(&info.name));
            }
            // Some servers name files by number and show another name.
            parts.part.push(info.display_name.as_bytes());
            parts.part.infos.push(info);
            if !parts.flush_if_full() {
                return false;
            }
        }
        true
    }

    fn lists(&self, name: &[u8]) -> bool {
        self.show_hidden || !name.starts_with(b".")
    }

    fn is_of(&self, root: &Path, show_hidden: bool) -> bool {
        self.show_hidden == show_hidden && self.root == root
    }

    /// Whether both list the same.
    pub(super) fn is_like(&self, other: &Self) -> bool {
        self.is_of(&other.root, other.show_hidden)
    }

    /// Whether this is of more use for the next search than `old`, an index of the same
    /// folder. One that was stopped early is not if it knows less.
    pub(super) fn supersedes(&self, old: &Self) -> bool {
        let (names, complete) = {
            let state = lock(&self.state);
            (
                state.names,
                state.finished.is_some() && state.queue.is_empty(),
            )
        };
        self.started >= old.started && (complete || names >= lock(&old.state).names)
    }
}

/// Adds the memory `more` to `memory`.
fn absorb(memory: &mut Option<Reserved>, more: Option<Reserved>) {
    match (memory.as_mut(), more) {
        (Some(memory), Some(more)) => memory.absorb(more),
        (None, more) => *memory = more,
        (Some(_), None) => {}
    }
}

/// An index of the names below a folder, which searches can use while it is still being
/// filled. Dropping it stops that.
pub struct TreeIndex {
    walk: Arc<Walk>,
    /// What an earlier search of the folder had listed, unless its memory was needed.
    earlier: Weak<Walk>,
}

impl TreeIndex {
    /// Starts listing everything below `root` in the background, without following links or
    /// entering other filesystems.
    pub fn open(root: &Path, show_hidden: bool) -> Self {
        Self::open_in(&SHARED, root, show_hidden)
    }

    /// [`Self::open`] using the given memory.
    pub(super) fn open_in(memory: &'static IndexMemory, root: &Path, show_hidden: bool) -> Self {
        let earlier = memory
            .find(|walk| walk.is_of(root, show_hidden))
            .map_or_else(Weak::new, |walk| Arc::downgrade(&walk));
        let walk = Arc::new(Walk::new(root, show_hidden, memory));
        // Not a task of the runtime, which would wait at exit for a server that is gone.
        let running = walk.clone();
        if let Err(err) = thread::Builder::new()
            .name("search-index".into())
            .spawn(move || running.run())
        {
            log::warn!("failed to search {}: {err}", root.display());
            lock(&walk.state).finished = Some(Instant::now());
        }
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
        self.walk.memory.retain(&self.walk);
    }

    /// The folder kept as number `position`, waiting for it while the walk goes on. `None`
    /// after the last one and once `cancelled`.
    pub(super) fn folder(
        &self,
        position: usize,
        cancelled: &AtomicBool,
    ) -> Option<Arc<IndexedFolder>> {
        let mut state = lock(&self.walk.state);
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
                .walk
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The folder number `position` of those that did not fit into the memory, with all
    /// below it. They are known once [`Self::folder`] returned `None`.
    pub(super) fn unkept_folder(&self, position: usize) -> Option<PathBuf> {
        let state = lock(&self.walk.state);
        if !state.full {
            return None;
        }
        state.queue.get(position).cloned()
    }

    /// Lists the folder `path` without keeping it; see [`Walk::list`].
    pub(super) fn list(
        &self,
        path: &Path,
        cancelled: &AtomicBool,
        each: &mut dyn FnMut(IndexedFolder, Vec<PathBuf>) -> bool,
    ) {
        self.walk.list(path, cancelled, each);
    }

    /// The entries an earlier search listed whose name `matches`, as their folder and
    /// position in it. They may have changed or be gone.
    pub(super) fn earlier_entries(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> impl Iterator<Item = (Arc<IndexedFolder>, usize)> {
        let folders = self
            .earlier
            .upgrade()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Memory of a test alone, as the others run at the same time.
    fn memory(limit: usize) -> &'static IndexMemory {
        Box::leak(Box::new(IndexMemory::new(limit)))
    }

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
        let visible = ["a.txt", "deep", "deep/er", "deep/er/b.txt", "deep/loop"];
        assert_eq!(
            listed(&TreeIndex::open_in(memory(1 << 20), root, false), root),
            visible
        );

        let mut all = visible.map(String::from).to_vec();
        all.extend([".hidden", ".hidden/c.txt", "deep/.d"].map(String::from));
        all.sort();
        assert_eq!(
            listed(&TreeIndex::open_in(memory(1 << 20), root, true), root),
            all
        );
    }

    #[test]
    fn names_that_are_not_unicode_are_kept_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(OsStr::from_bytes(b"d\xe9j\xe0"));
        put(&folder, &["in.txt"]);
        let file = folder.join(OsStr::from_bytes(b"caf\xe9.txt"));
        fs::write(&file, "text").unwrap();
        fs::write(folder.join(OsStr::from_bytes(b".\xe9")), "text").unwrap();

        let tree = TreeIndex::open_in(memory(1 << 20), dir.path(), false);
        let shown = "d\u{fffd}j\u{fffd}";
        assert_eq!(
            listed(&tree, dir.path()),
            [
                shown.to_string(),
                format!("{shown}/caf\u{fffd}.txt"),
                format!("{shown}/in.txt"),
            ]
        );
        let listed = tree.folder(1, &AtomicBool::new(false)).unwrap();
        let paths: Vec<_> = (0..listed.len()).map(|i| listed.path_of(i)).collect();
        assert!(paths.contains(&file), "{paths:?}");
    }

    #[cfg(feature = "gvfs")]
    #[test]
    fn a_listing_through_gio_describes_its_entries_and_enters_no_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, &["a.txt", ".hidden.txt", "deep/b.txt"]);
        symlink(root, root.join("loop")).unwrap();
        let walk = Walk::new(root, false, memory(1 << 20));
        assert!(walk.source.set(Source::Gvfs).is_ok());
        let mut listed = Vec::new();
        walk.list(root, &AtomicBool::new(false), &mut |part, subfolders| {
            listed.push((part, subfolders));
            true
        });
        let [(folder, subfolders)] = &listed[..] else {
            panic!("{} parts", listed.len());
        };
        assert_eq!(subfolders, &[root.join("deep")]);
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
        assert!(listed(&TreeIndex::open_in(memory(1 << 20), &gone, false), &gone).is_empty());
    }

    #[test]
    fn waiting_for_more_folders_ends_when_cancelled() {
        // A walk that never lists anything, as on a server that does not answer
        let tree = TreeIndex {
            walk: Arc::new(Walk::new(Path::new("/"), false, memory(1 << 20))),
            earlier: Weak::new(),
        };
        let cancelled = AtomicBool::new(false);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| tree.folder(0, &cancelled).is_none());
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
        let memory = memory(1 << 20);
        let first = TreeIndex::open_in(memory, root, false);
        assert_eq!(first.earlier_entries(|_| true).count(), 0);
        listed(&first, root);
        assert!(first.serves(root, false));
        assert!(!first.serves(root, true));
        assert!(!first.serves(&root.join("deep"), false));
        drop(first);

        let second = TreeIndex::open_in(memory, root, false);
        let known: Vec<_> = second.earlier_entries(|name| name == "a.txt").collect();
        let [(folder, position)] = &known[..] else {
            panic!("{} entries", known.len());
        };
        assert_eq!(folder.path_of(*position), root.join("a.txt"));

        // What was removed since is known to be gone when it is looked up
        assert!(folder.entry(*position, true).is_some());
        fs::remove_file(root.join("a.txt")).unwrap();
        assert!(folder.entry(*position, true).is_none());
        let hidden_too = TreeIndex::open_in(memory, root, true);
        assert_eq!(hidden_too.earlier_entries(|_| true).count(), 0);
    }

    /// Waits until `tree` is complete or its memory is used up, and its thread has ended,
    /// which until then keeps the memory of the index.
    fn settle(tree: &TreeIndex) {
        while lock(&tree.walk.state).finished.is_none() || Arc::strong_count(&tree.walk) > 1 {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// 40 folders with 25 files each.
    fn wide_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for folder in 0..40 {
            let folder = dir.path().join(format!("folder-{folder}"));
            fs::create_dir(&folder).unwrap();
            for file in 0..25 {
                fs::write(folder.join(format!("a-rather-long-name-{file}")), "").unwrap();
            }
        }
        dir
    }

    #[test]
    fn an_index_stays_within_its_memory_and_gives_it_back() {
        let dir = wide_tree();
        let whole = memory(usize::MAX);
        let tree = TreeIndex::open_in(whole, dir.path(), false);
        settle(&tree);
        assert_eq!(lock(&tree.walk.state).names, 40 * 26);
        assert!(tree.unkept_folder(0).is_none());
        let needed = whole.used();
        assert!(needed > 40 * 25 * "a-rather-long-name-1".len(), "{needed}");

        let small = memory(needed / 2);
        let tree = TreeIndex::open_in(small, dir.path(), false);
        settle(&tree);
        assert!(small.used() <= needed / 2);
        let names = lock(&tree.walk.state).names;
        assert!(names > 0 && names < 40 * 26, "{names}");
        assert!(tree.unkept_folder(0).is_some());

        // Kept for the next search until the limit does not allow it
        drop(tree);
        assert!(small.used() > 0);
        small.set_limit(0);
        assert_eq!(small.used(), 0);
        let tree = TreeIndex::open_in(small, dir.path(), false);
        settle(&tree);
        assert_eq!(small.used(), 0);
        assert_eq!(tree.unkept_folder(0).as_deref(), Some(dir.path()));
    }

    #[test]
    fn a_new_index_takes_the_memory_of_earlier_ones() {
        let (first, second) = (wide_tree(), wide_tree());
        let whole = memory(usize::MAX);
        let tree = TreeIndex::open_in(whole, first.path(), false);
        settle(&tree);
        let memory = memory(whole.used() * 3 / 2);
        for dir in [&first, &second] {
            let tree = TreeIndex::open_in(memory, dir.path(), false);
            settle(&tree);
            assert_eq!(lock(&tree.walk.state).names, 40 * 26);
        }
        assert!(
            memory
                .find(|walk| walk.is_of(first.path(), false))
                .is_none()
        );
        assert!(
            memory
                .find(|walk| walk.is_of(second.path(), false))
                .is_some()
        );
    }

    #[test]
    fn a_large_folder_is_listed_in_parts() {
        let dir = tempfile::tempdir().unwrap();
        for file in 0..=PART_NAMES {
            fs::write(dir.path().join(file.to_string()), "").unwrap();
        }
        let tree = TreeIndex::open_in(memory(1 << 20), dir.path(), false);
        settle(&tree);
        let lengths = lock(&tree.walk.state)
            .folders
            .iter()
            .map(|part| part.len())
            .collect::<Vec<_>>();
        assert_eq!(lengths, [PART_NAMES, 1]);
        assert_eq!(listed(&tree, dir.path()).len(), PART_NAMES + 1);
    }

    /// A thread that finds no index left to drop must wait for the one being dropped.
    #[test]
    fn threads_that_need_memory_at_once_all_get_it() {
        let dir = wide_tree();
        for _ in 0..50 {
            let whole = memory(usize::MAX);
            let tree = TreeIndex::open_in(whole, dir.path(), false);
            settle(&tree);
            let limit = whole.used();
            drop(tree);
            whole.set_limit(limit);
            let start = std::sync::Barrier::new(4);
            thread::scope(|scope| {
                let threads: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            let reserved = whole.reserve(limit / 4);
                            let got = reserved.is_some();
                            start.wait();
                            got
                        })
                    })
                    .collect();
                assert!(threads.into_iter().all(|thread| thread.join().unwrap()));
            });
        }
    }
}
