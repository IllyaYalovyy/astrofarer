//! Folder contents shown in Details, counted only when the user asks.
//!
//! Results belong to the location and survive rescans unless a change is known.
//! Leaving the location forgets them, which also stops walks that are still running.

use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::{Subscription, stream};
use notify_debouncer_full::DebouncedEvent;
use rustc_hash::{FxHashMap, FxHashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::{Command, Message, Tab};
use crate::ask;
use crate::dir_size::calculate_dir_size;
use crate::item::{DirProgress, DirSize, Item, ItemMetadata, item_from_path};
use crate::location::Location;
use crate::operation::Controller;

/// Longest a partial directory size is withheld from the UI.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Tells walks apart, so that late news of an abandoned one is ignored.
static NEXT_WALK: AtomicU64 = AtomicU64::new(0);

/// Forwards a partial size to the UI. A full channel only skips this update;
/// `false` means the receiver is gone and the walk should stop.
pub(super) fn send_dir_progress(
    output: &mut futures::channel::mpsc::Sender<Message>,
    id: u64,
    progress: DirProgress,
) -> bool {
    match output.try_send(Message::DirectorySizeProgress(id, progress)) {
        Ok(()) => true,
        Err(err) => !err.is_disconnected(),
    }
}

fn run_walk((id, path): &(u64, PathBuf)) -> impl futures::Stream<Item = Message> + use<> {
    let (id, path) = (*id, path.clone());
    stream::channel(
        1,
        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
            let mut progress_output = output.clone();
            // Dropping the subscription drops the walk, which stops its threads.
            let result = calculate_dir_size(
                &path,
                Controller::default(),
                PROGRESS_INTERVAL,
                |progress| send_dir_progress(&mut progress_output, id, progress),
            )
            .await;
            let size = match result {
                Ok(total) => DirSize::Directory {
                    counted: total.progress,
                    partial: total.incomplete,
                },
                Err(err) => {
                    log::warn!(
                        "failed to calculate directory size of {}: {err}",
                        path.display()
                    );
                    DirSize::Error(err.to_string())
                }
            };
            if let Err(err) = output.send(Message::DirectorySize(id, size)).await {
                log::warn!(
                    "failed to send directory size for {}: {err}",
                    path.display()
                );
            }
            std::future::pending().await
        },
    )
}

/// Files of the listing that changed. A stalled drive answers none, so only one question at a time
/// is asked for a location.
#[derive(Debug, Default)]
pub(super) struct ChangedFiles {
    waiting: FxHashSet<PathBuf>,
    /// The location asked about, until the answer comes
    asking: Option<Location>,
}

/// The information already read for the immediate contents of the open folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListedEntry {
    modified: Option<SystemTime>,
    bytes: Option<u64>,
    children: Option<usize>,
    is_symlink: bool,
}

pub(super) type Listing = FxHashMap<OsString, ListedEntry>;

fn listing(items: &[Item]) -> Listing {
    items
        .iter()
        .filter_map(|item| {
            Some((
                item.path_opt()?.file_name()?.to_os_string(),
                ListedEntry {
                    modified: item.metadata.modified(),
                    bytes: item.metadata.file_size(),
                    children: item.metadata.children_count().copied(),
                    is_symlink: item.is_symlink,
                },
            ))
        })
        .collect()
}

/// A Details count and the folder it describes.
#[derive(Debug)]
pub(super) struct DirCount {
    path: PathBuf,
    /// The alternate name from a scan through a folder shortcut.
    listed_path: Option<PathBuf>,
    modified: Option<SystemTime>,
    listing: Option<Arc<Listing>>,
    size: DirSize,
}

/// Applies the folder metadata from a fresh listing. A count from an initial
/// scan through a folder shortcut can subsequently be listed by its real path.
pub(super) fn relist(
    counts: &mut FxHashMap<PathBuf, DirCount>,
    listed: &FxHashMap<&Path, Option<SystemTime>>,
    current: Option<&Arc<Listing>>,
) {
    let mut renamed = Vec::new();
    counts.retain(|path, count| {
        if let Some(previous) = &count.listing
            && Some(previous) != current
        {
            return false;
        }
        if let Some(modified) = listed.get(path.as_path()) {
            return *modified == count.modified;
        }
        if let Some(listed_path) = &count.listed_path
            && let Some(modified) = listed.get(listed_path.as_path())
        {
            if *modified != count.modified {
                return false;
            }
            renamed.push((path.clone(), listed_path.clone()));
        }
        true
    });
    for (previous, current) in renamed {
        if let Some(count) = counts.remove(&previous) {
            counts.entry(current).or_insert(count);
        }
    }
}

impl Tab {
    /// Records the complete scan before any rows are hidden by the view.
    pub(crate) fn record_dir_size_scan(&mut self, items: &[Item]) {
        let listed = items
            .iter()
            .filter(|item| item.metadata.is_dir())
            .filter_map(|item| Some((item.path_opt()?.as_path(), item.metadata.modified())))
            .collect();
        let current = matches!(self.location, Location::Path(_)).then(|| Arc::new(listing(items)));
        relist(&mut self.dir_sizes, &listed, current.as_ref());
        self.dir_size_listing = current;
    }

    /// Notes a change of the file at `path`, for [`Self::look_up_changed_files`]. A file hidden
    /// by a chooser filter is still part of the scan.
    pub(crate) fn notice_changed_file(&mut self, path: &Path) {
        let listed = self.listed_name(path).is_some_and(|name| {
            self.dir_size_listing
                .as_ref()
                .is_some_and(|listing| listing.contains_key(name))
        });
        let shown = || {
            let mut items = self.items_opt.iter().flatten();
            items.any(|item| item.path_opt().is_some_and(|item| item == path))
        };
        if listed || shown() {
            self.changed_files.waiting.insert(path.to_owned());
        }
    }

    /// The name of the file at `path` if it is in the open folder.
    fn listed_name<'a>(&self, path: &'a Path) -> Option<&'a OsStr> {
        match &self.location {
            Location::Path(folder) if path.parent() == Some(folder.as_path()) => path.file_name(),
            _ => None,
        }
    }

    /// Asks for the metadata of the files that changed.
    pub(crate) fn look_up_changed_files(&mut self) -> Option<Command> {
        if self.changed_files.asking.as_ref() == Some(&self.location)
            || self.changed_files.waiting.is_empty()
        {
            return None;
        }
        self.changed_files.asking = Some(self.location.clone());
        let changed = std::mem::take(&mut self.changed_files.waiting);
        let location = self.location.clone();
        let in_search = matches!(location, Location::Search(..));
        let sizes = self.config.icon_sizes;
        let files = move || {
            let metadata = |path: PathBuf| {
                // Only in a search do changes inside a folder of the listing arrive here
                let read = if in_search {
                    item_from_path(&path, sizes).map(|item| item.metadata)
                } else {
                    let metadata = std::fs::metadata(&path).map_err(|err| err.to_string());
                    metadata.map(|metadata| ItemMetadata::Path {
                        metadata,
                        children_opt: None,
                    })
                };
                match read {
                    Ok(metadata) => Some((path, metadata)),
                    Err(err) => {
                        log::warn!("failed to reload metadata for {}: {err}", path.display());
                        None
                    }
                }
            };
            changed.into_iter().filter_map(metadata).collect()
        };
        let files = cosmic::Task::future(ask::away(files))
            .map(move |files| Message::ChangedFiles(location.clone(), files.unwrap_or_default()));
        Some(Command::Iced(files.into()))
    }

    /// Refreshes the metadata of files that changed in both the scan and the visible rows.
    pub(super) fn refresh_changed_files(&mut self, files: Vec<(PathBuf, ItemMetadata)>) {
        self.changed_files.asking = None;
        self.outdate_properties();
        for (path, read) in files {
            let ItemMetadata::Path {
                metadata,
                children_opt: children,
            } = read
            else {
                continue;
            };
            if let Some(name) = self.listed_name(&path)
                && let Some(listing) = &mut self.dir_size_listing
                && let Some(entry) = Arc::make_mut(listing).get_mut(name)
            {
                entry.modified = metadata.modified().ok();
                entry.bytes = (!metadata.is_dir()).then_some(metadata.len());
            }
            if let Some(item) = self
                .items_opt
                .iter_mut()
                .flatten()
                .find(|item| item.path_opt().is_some_and(|item| *item == path))
                && let ItemMetadata::Path {
                    metadata: previous,
                    children_opt,
                } = &mut item.metadata
            {
                *previous = metadata;
                *children_opt = children.or(*children_opt);
            }
        }
    }

    /// Nonrecursive watches cover the immediate contents of counted folders.
    pub(crate) fn dir_size_watch_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.dir_sizes.values().map(|count| &count.path)
    }

    /// Discards counts affected by a known change, including unfinished walks.
    pub(crate) fn invalidate_dir_sizes(&mut self, changed: &Path) {
        self.dir_sizes.retain(|path, count| {
            ![path.as_path(), count.path.as_path()]
                .into_iter()
                .chain(count.listed_path.as_deref())
                .any(|path| path.starts_with(changed) || changed.starts_with(path))
        });
    }

    /// Applies filesystem notifications, refreshing affected search result rows
    /// without throwing away their selection or restarting the search.
    pub(crate) fn invalidate_dir_size_events(&mut self, events: &[DebouncedEvent]) {
        if matches!(self.location, Location::Search(..)) {
            let changed: Vec<_> = events
                .iter()
                .filter(|event| !event.kind.is_access())
                .flat_map(|event| &event.paths)
                .filter_map(|path| path.parent())
                .collect();
            let counted = self.items_opt.iter().flatten().filter_map(Item::path_opt);
            let changed: Vec<_> = counted
                .filter(|path| {
                    self.dir_sizes.get(*path).is_some_and(|count| {
                        changed.contains(&count.path.as_path()) || changed.contains(&path.as_path())
                    })
                })
                .cloned()
                .collect();
            self.changed_files.waiting.extend(changed);
        }
        for event in events {
            if event.need_rescan() {
                self.dir_sizes.clear();
            } else if !event.kind.is_access() {
                for path in &event.paths {
                    self.invalidate_dir_sizes(path);
                }
            }
        }
    }

    /// A refresh may discover changes for which no notification arrived.
    pub(super) fn refresh_dir_sizes(&mut self) {
        self.dir_sizes.retain(|path, count| {
            std::fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_dir() && metadata.modified().ok() == count.modified
            })
        });
    }

    /// The open folder's preview may have come from a scan through a shortcut.
    fn dir_size_key<'a>(&'a self, path: &'a Path) -> &'a Path {
        if self
            .parent_item_opt
            .as_ref()
            .and_then(|item| item.path_opt())
            .is_some_and(|parent| parent == path)
            && let Location::Path(location) = &self.location
        {
            location
        } else {
            path
        }
    }

    /// What was counted of `item`; `None` until the user asks for it.
    pub(crate) fn dir_size(&self, item: &Item) -> Option<&DirSize> {
        self.dir_sizes
            .get(self.dir_size_key(item.path_opt()?))
            .map(|count| &count.size)
    }

    /// Starts counting the folders; ones already being counted carry on.
    pub(super) fn calculate_dir_sizes(&mut self, paths: Vec<PathBuf>) {
        for requested in paths {
            let path = self.dir_size_key(&requested).to_owned();
            if !matches!(
                self.dir_sizes.get(&path).map(|count| &count.size),
                Some(DirSize::Calculating(..))
            ) {
                let id = NEXT_WALK.fetch_add(1, Ordering::Relaxed);
                let size = DirSize::Calculating(id, DirProgress::default());
                let watched = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                let listed_path = if requested != path {
                    Some(requested)
                } else if let Location::Path(location) = &self.location
                    && path.parent() != Some(location.as_path())
                    && self
                        .parent_item_opt
                        .as_ref()
                        .and_then(|item| item.path_opt())
                        .is_some_and(|parent| path.parent() == Some(parent.as_path()))
                {
                    path.file_name().map(|name| location.join(name))
                } else {
                    None
                };
                let modified = std::fs::metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    .ok();
                let listing = if matches!(&self.location, Location::Path(location) if location == &watched)
                {
                    self.dir_size_listing.clone()
                } else {
                    None
                };
                self.dir_sizes.insert(
                    path,
                    DirCount {
                        path: watched,
                        listed_path,
                        modified,
                        listing,
                        size,
                    },
                );
            }
        }
    }

    /// Takes news of walk `id`, unless it has finished or was forgotten.
    pub(super) fn update_dir_size(&mut self, id: u64, size: DirSize) {
        if let Some(current) = self
            .dir_sizes
            .values_mut()
            .map(|count| &mut count.size)
            .find(|current| matches!(current, DirSize::Calculating(i, _) if *i == id))
        {
            *current = size;
        }
    }

    /// The walks the user asked for, whatever is selected or shown meanwhile.
    pub(crate) fn dir_size_subscriptions(
        &self,
    ) -> impl Iterator<Item = Subscription<Message>> + '_ {
        self.dir_sizes
            .values()
            .filter_map(|count| match &count.size {
                DirSize::Calculating(id, _) => {
                    Some(Subscription::run_with((*id, count.path.clone()), run_walk))
                }
                DirSize::Directory { .. } | DirSize::Error(_) => None,
            })
    }
}
