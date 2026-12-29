//! The search a tab shows: running it in the background and listing its results.

use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::{Alignment, Length, Subscription, stream};
use cosmic::{Element, theme, widget};
use rustc_hash::FxHashSet;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::{Message, Tab};
use crate::config::IconSizes;
use crate::fl;
use crate::item::{Item, SearchItem};
use crate::location::{Location, SearchLocation};
use crate::scan::{
    EntryFacts, FoundBy, MAX_SEARCH_RESULTS, SearchFeed, SearchOutcome, SearchProgress,
    SearchQuery, TreeIndex, scan_search, scan_search_contents,
};
use crate::type_filter::TypeFilter;

/// How long a term must stand before names are searched, so that a word typed at once is
/// one search.
const NAME_DELAY: Duration = Duration::from_millis(50);
/// The same before files are read, which costs far more.
const CONTENT_DELAY: Duration = Duration::from_millis(300);
/// How often the counts of a running search are shown anew.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
/// Fixed so that the items can be laid out in what is left of the view.
pub(super) const SEARCH_STATUS_HEIGHT: f32 = 32.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Running,
    Finished,
    /// Ended by the user, with partial results.
    Stopped,
}

/// The state of the search a tab shows.
#[derive(Default)]
pub(super) struct TabSearch {
    phase: Phase,
    /// The names to search, kept while only the term changes.
    tree: Option<Arc<TreeIndex>>,
    /// The running search, once it began.
    context: Option<SearchContext>,
    /// What the finished search could not do.
    outcome: SearchOutcome,
    /// Results of the previous term which this one has not found yet. They match it too,
    /// so they are shown meanwhile.
    unconfirmed: FxHashSet<PathBuf>,
    /// Results whose names do not match, listed after the others.
    by_contents: FxHashSet<PathBuf>,
}

/// Whether plain words are also searched in contents.
static SEARCH_CONTENTS: AtomicBool = AtomicBool::new(true);

/// Sets whether a search for names goes on in the contents of files.
pub fn set_search_contents(search: bool) {
    SEARCH_CONTENTS.store(search, Ordering::Relaxed);
}

/// Whether the search for `query` in `scope` goes on in contents after the names.
fn continues_in_contents(scope: &SearchLocation, query: &SearchQuery) -> bool {
    SEARCH_CONTENTS.load(Ordering::Relaxed)
        && !matches!(scope, SearchLocation::Trash)
        && query.for_contents().is_some()
}

/// What a running search tells while it runs.
#[derive(Clone, Debug)]
pub struct SearchContext {
    progress: Arc<SearchProgress>,
    /// The search reads file contents.
    reads_contents: bool,
}

/// A running search that reads file contents, as the operations panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchActivity {
    /// Where it searches.
    pub scope: SearchLocation,
    /// The search text as typed.
    pub term: String,
    /// Files and folders looked at.
    pub checked: u64,
    /// Files whose contents were checked.
    pub read: u64,
    /// Results found so far.
    pub found: usize,
}

/// A search to run, identified by its location, which tells when it was started.
#[derive(Clone)]
struct SearchRun {
    location: Location,
    tree: Option<Arc<TreeIndex>>,
    sizes: IconSizes,
    /// Applied before the results are limited in number, so that other types crowd out none.
    filter: Option<Arc<TypeFilter>>,
}

impl Hash for SearchRun {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.location.hash(state);
    }
}

impl SearchRun {
    /// Searches after a short delay, passing the results to `feed`.
    fn scan(
        &self,
        cancelled: &AtomicBool,
        progress: &SearchProgress,
        feed: &SearchFeed,
    ) -> SearchOutcome {
        /// Ends the delivery of results even if the search panicked.
        struct Finish<'a>(&'a SearchFeed);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.finish();
            }
        }
        let _finish = Finish(feed);

        let Location::Search(scope, term, show_hidden, start) = &self.location else {
            return SearchOutcome::default();
        };
        let Some(query) = SearchQuery::parse(term) else {
            return SearchOutcome::default();
        };
        // Returns `false` if the search was cancelled meanwhile
        let wait = |delay| {
            while start.elapsed() < delay && !cancelled.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(5));
            }
            !cancelled.load(Ordering::Relaxed)
        };
        if !wait(if query.searches_contents() {
            CONTENT_DELAY
        } else {
            NAME_DELAY
        }) {
            return SearchOutcome::default();
        }
        let push = |item: SearchItem, line, found_by| {
            if self
                .filter
                .as_ref()
                .is_none_or(|filter| item.is_admitted_by(filter))
            {
                feed.push(item, line, found_by);
            }
            true
        };
        let begun = Instant::now();
        let mut outcome = scan_search(
            scope,
            term,
            *show_hidden,
            self.tree.as_deref(),
            cancelled,
            progress,
            |item, line| push(item, line, FoundBy::Name),
        );
        if continues_in_contents(scope, &query) && !feed.is_full() && wait(CONTENT_DELAY) {
            log::info!("searched names for {term:?} in {:?}", begun.elapsed());
            outcome = outcome.and(scan_search_contents(
                scope,
                term,
                *show_hidden,
                self.tree.as_deref(),
                cancelled,
                progress,
                |item, line| push(item, line, FoundBy::Contents),
            ));
        }
        log::info!(
            "searched for {term:?} in {scope} in {:?}{}",
            begun.elapsed(),
            if cancelled.load(Ordering::Relaxed) {
                " (cancelled)"
            } else {
                ""
            },
        );
        outcome
    }

    async fn run(self, mut output: futures::channel::mpsc::Sender<Message>) {
        /// Dropping the subscription (another term, a cleared search, a closed tab) stops
        /// the scan, even between results.
        struct CancelOnDrop(Arc<AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let Location::Search(scope, term, ..) = &self.location else {
            return;
        };
        let location = self.location.clone();
        let progress = Arc::new(SearchProgress::default());
        let context = SearchContext {
            progress: progress.clone(),
            reads_contents: SearchQuery::parse(term).is_some_and(|query| {
                query.searches_contents() || continues_in_contents(scope, &query)
            }),
        };
        if output
            .send(Message::SearchContext(location.clone(), context))
            .await
            .is_err()
        {
            return;
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(cancelled.clone());
        let feed = Arc::new(SearchFeed::default());
        // Only one batch waits for the GUI; further results join the next one.
        let (sender, mut batches) = tokio::sync::mpsc::channel(1);
        let sizes = self.sizes;
        let delivered = feed.clone();
        tokio::task::spawn_blocking(move || {
            delivered.deliver(sizes, |batch| sender.blocking_send(batch).is_ok());
        });
        let scan = tokio::task::spawn_blocking(move || self.scan(&cancelled, &progress, &feed));
        let mut redraw = tokio::time::interval(PROGRESS_INTERVAL);
        redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                batch = batches.recv() => match batch {
                    Some(batch) => Message::SearchResults(location.clone(), batch),
                    None => break,
                },
                _ = redraw.tick() => Message::SearchProgressed,
            };
            if output.send(message).await.is_err() {
                return;
            }
        }
        let outcome = scan.await.unwrap_or_else(|err| {
            log::warn!("search failed: {err}");
            SearchOutcome::default()
        });
        let _ = output
            .send(Message::SearchFinished(location, outcome))
            .await;
    }
}

impl Tab {
    /// Prepares the search of the current location, or forgets the one shown before.
    /// `earlier` are the results shown until now if only the term changed.
    pub(super) fn begin_search(&mut self, earlier: Option<Vec<Item>>) {
        let old_tree = self.search.tree.take();
        self.search = TabSearch::default();
        let Location::Search(scope, term, show_hidden, _) = &self.location else {
            return;
        };
        let query = SearchQuery::parse(term);
        if query.is_none() {
            self.search.phase = Phase::Finished;
        }
        if let SearchLocation::Path(root) = scope {
            self.search.tree = match old_tree {
                Some(tree) if earlier.is_some() && tree.serves(root, *show_hidden) => Some(tree),
                old if query.is_some() => {
                    if let Some(old) = old {
                        old.retire();
                    }
                    Some(Arc::new(TreeIndex::open(root, *show_hidden)))
                }
                _ => None,
            };
        }

        let mut items = earlier.unwrap_or_default();
        // Items do not tell enough about the other filters.
        items.retain(|item| {
            query.as_ref().is_some_and(|query| {
                let size = item.metadata.file_size().unwrap_or_default();
                query.needs_only_basic_facts()
                    && query.matches_name(&item.name)
                    && query.matches_filters(&EntryFacts {
                        name: &item.name,
                        is_dir: item.metadata.is_dir(),
                        size,
                        modified: None,
                        created: None,
                    })
            })
        });
        for item in &mut items {
            item.state.selected = false;
            item.state.highlighted = false;
        }
        self.search.unconfirmed = items
            .iter()
            .filter_map(|item| item.path_opt().cloned())
            .collect();
        self.items_opt = Some(items);
    }

    /// The search of this tab for the runtime to run, until it is stopped.
    pub(super) fn search_subscription(&self) -> Option<Subscription<Message>> {
        if !matches!(self.location, Location::Search(..)) || self.search.phase == Phase::Stopped {
            return None;
        }
        let run = SearchRun {
            location: self.location.clone(),
            tree: self.search.tree.clone(),
            sizes: self.config.icon_sizes,
            filter: self.type_filter.clone(),
        };
        Some(Subscription::run_with(run, |run| {
            let run = run.clone();
            stream::channel(2, move |output| async move {
                run.run(output).await;
                std::future::pending().await
            })
        }))
    }

    /// Runs the search shown once more, without the results found so far.
    pub(super) fn restart_search(&mut self) {
        if let Location::Search(.., start) = &mut self.location {
            // Another location, so that results still on the way are dropped
            *start = Instant::now();
            self.items_opt = None;
            self.scroll_opt = None;
            self.select_focus = None;
            self.begin_search(Some(Vec::new()));
        }
    }

    pub(super) fn search_began(&mut self, location: &Location, context: SearchContext) {
        if *location == self.location && self.search.phase == Phase::Running {
            self.search.context = Some(context);
        }
    }

    /// Lists `results` of the running search among those shown, the last changed first.
    pub(super) fn add_search_results(&mut self, location: &Location, results: Vec<Item>) {
        if *location != self.location || self.search.phase != Phase::Running {
            return;
        }
        let query = match location {
            Location::Search(_, term, ..) => SearchQuery::parse(term),
            _ => None,
        };
        let mut by_contents = std::mem::take(&mut self.search.by_contents);
        self.change_search_items(|items, unconfirmed| {
            for mut item in results {
                if let Some(path) = item.path_opt()
                    && unconfirmed.remove(path)
                    && let Some(shown) = items.iter().position(|old| old.path_opt() == Some(path))
                {
                    let old = items.remove(shown);
                    if item.metadata.modified() == old.metadata.modified() {
                        item.thumbnail_opt = item.thumbnail_opt.or(old.thumbnail_opt);
                    }
                    item.state = old.state;
                }
                if let Some(path) = item.path_opt()
                    && query.as_ref().is_some_and(|q| !q.matches_name(&item.name))
                {
                    by_contents.insert(path.clone());
                }
                let rank = |item: &Item| {
                    let by_name = item.path_opt().is_none_or(|p| !by_contents.contains(p));
                    (by_name, item.metadata.modified())
                };
                let index = items.partition_point(|other| rank(other) >= rank(&item));
                items.insert(index, item);
            }
            items.truncate(MAX_SEARCH_RESULTS);
        });
        self.search.by_contents = by_contents;
    }

    pub(super) fn search_finished(&mut self, location: &Location, outcome: SearchOutcome) {
        if *location != self.location || self.search.phase != Phase::Running {
            return;
        }
        self.change_search_items(|items, unconfirmed| {
            items.retain(|item| {
                item.path_opt()
                    .is_none_or(|path| !unconfirmed.contains(path))
            });
            unconfirmed.clear();
        });
        self.search.outcome = outcome;
        self.search.context = None;
        self.search.phase = Phase::Finished;
    }

    /// Stops the running search and keeps its results so far. The subscription ends with it.
    pub(super) fn stop_search(&mut self) {
        if self.search.context.take().is_some() {
            self.search.phase = Phase::Stopped;
            self.search.tree = None;
        }
    }

    /// Changes the listed results, see [`Tab::change_items`].
    fn change_search_items(
        &mut self,
        change: impl FnOnce(&mut Vec<Item>, &mut FxHashSet<PathBuf>),
    ) {
        let mut unconfirmed = std::mem::take(&mut self.search.unconfirmed);
        self.change_items(|items| change(items, &mut unconfirmed));
        self.search.unconfirmed = unconfirmed;
    }

    /// Whether `item` was found by its contents and not by its name.
    pub(super) fn is_found_by_contents(&self, item: &Item) -> bool {
        !self.search.by_contents.is_empty()
            && item
                .path_opt()
                .is_some_and(|path| self.search.by_contents.contains(path))
    }

    /// Whether the finished search left out the contents of files on a network drive.
    pub(super) fn search_missed_remote_contents(&self) -> bool {
        matches!(self.location, Location::Search(..))
            && self.search.outcome.remote_contents_left_out
    }

    /// Whether the search shown may still find more.
    pub(super) fn is_searching(&self) -> bool {
        matches!(self.location, Location::Search(..)) && self.search.phase == Phase::Running
    }

    /// The row under the results that tells whether the search still runs. A stopped search
    /// has a note of its own instead.
    pub(super) fn search_status(&self) -> Option<Element<'_, Message>> {
        let Location::Search(_, term, ..) = &self.location else {
            return None;
        };
        SearchQuery::parse(term)?;
        let icon: Element<'_, Message> = match self.search.phase {
            Phase::Running => widget::indeterminate_circular().size(16.0).into(),
            Phase::Finished => widget::icon::from_name("object-select-symbolic")
                .size(16)
                .icon()
                .into(),
            Phase::Stopped => return None,
        };
        let spacing = theme::spacing();
        let row = widget::row::with_capacity(2)
            .push(icon)
            .push(widget::text::body(self.search_status_label()))
            .align_y(Alignment::Center)
            .spacing(spacing.space_xxs);
        Some(
            widget::container(row)
                .padding([0, spacing.space_s])
                .width(Length::Fill)
                .height(Length::Fixed(SEARCH_STATUS_HEIGHT))
                .align_y(Alignment::Center)
                .into(),
        )
    }

    pub(super) fn search_status_label(&self) -> String {
        if self.search.phase != Phase::Running {
            return fl!("search-finished");
        }
        let counts = self.search.context.as_ref().map(|context| {
            let progress = &context.progress;
            (progress.checked(), progress.read())
        });
        match counts {
            None | Some((0, _)) => fl!("searching"),
            Some((checked, 0)) => fl!("search-running-names", checked = checked),
            Some((checked, read)) => {
                fl!("search-running-contents", checked = checked, read = read)
            }
        }
    }

    /// The running search of this tab, if it reads file contents.
    pub fn search_activity(&self) -> Option<SearchActivity> {
        let context = self.search.context.as_ref().filter(|c| c.reads_contents)?;
        let Location::Search(scope, term, ..) = &self.location else {
            return None;
        };
        Some(SearchActivity {
            scope: scope.clone(),
            term: term.clone(),
            checked: context.progress.checked(),
            read: context.progress.read(),
            found: self.items_opt.as_ref().map_or(0, Vec::len),
        })
    }

    /// Marks the search of this tab as running without starting it, and
    /// returns its progress to count with.
    #[cfg(test)]
    pub(crate) fn begin_search_for_test(&mut self) -> Arc<SearchProgress> {
        let progress = Arc::new(SearchProgress::default());
        self.search.context = Some(SearchContext {
            progress: progress.clone(),
            reads_contents: SearchQuery::parse(match &self.location {
                Location::Search(_, term, ..) => term,
                _ => "",
            })
            .is_some_and(|query| query.searches_contents()),
        });
        progress
    }

    /// The counts of the running search.
    #[cfg(test)]
    pub(super) fn search_progress_for_test(&self) -> Arc<SearchProgress> {
        let context = self.search.context.as_ref();
        context.expect("a running search").progress.clone()
    }

    /// Whether this tab shows the partial results of a stopped search.
    pub fn search_stopped(&self) -> bool {
        self.search.phase == Phase::Stopped && matches!(self.location, Location::Search(..))
    }

    /// Whether the finished search left out PDFs for want of a program to read them.
    pub(super) fn search_missed_pdfs(&self) -> bool {
        matches!(self.location, Location::Search(..)) && self.search.outcome.pdf_extractor_missing
    }

    /// Whether the finished search left out files whose creation time is not known.
    pub(super) fn search_missed_creation_times(&self) -> bool {
        matches!(self.location, Location::Search(..)) && self.search.outcome.creation_time_missing
    }
}
