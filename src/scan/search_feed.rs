//! Hands the results of a running search to its tab as list items. Making an item can
//! read the file and ask its server, so the GUI thread must not do it.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::config::IconSizes;
use crate::item::{Item, SearchItem, item_from_search_item};
use crate::scan::MatchingLine;

/// Results shown for a search: those found by name and then those changed last.
pub(crate) const MAX_SEARCH_RESULTS: usize = 200;
/// The shortest time between two batches, as each one lays out the list again.
const BATCH_INTERVAL: Duration = Duration::from_millis(100);

/// What a result was found by. The later ones are shown first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FoundBy {
    Contents,
    Name,
}

/// The results to show are those with the highest rank.
type Rank = (FoundBy, Option<SystemTime>);

#[derive(Default)]
struct FeedState {
    waiting: Vec<(Rank, SearchItem, Option<MatchingLine>)>,
    /// The highest ranks handed out.
    best: BinaryHeap<Reverse<Rank>>,
    /// How many results were found by name.
    named: usize,
    finished: bool,
}

impl FeedState {
    /// Whether an item of `rank` is among those shown.
    fn wants(&self, rank: Rank) -> bool {
        self.best.len() < MAX_SEARCH_RESULTS
            || self
                .best
                .peek()
                .is_none_or(|Reverse(lowest)| rank > *lowest)
    }

    /// Forgets the waiting results that cannot be shown.
    fn prune(&mut self) {
        self.waiting.sort_by_key(|(rank, ..)| Reverse(*rank));
        self.waiting.truncate(MAX_SEARCH_RESULTS);
    }
}

/// Collects the results of one search from its threads.
#[derive(Default)]
pub(crate) struct SearchFeed {
    state: Mutex<FeedState>,
    changed: Condvar,
}

impl SearchFeed {
    fn lock(&self) -> MutexGuard<'_, FeedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, item: SearchItem, line: Option<MatchingLine>, found_by: FoundBy) {
        let rank = (found_by, item.modified());
        let mut state = self.lock();
        if found_by == FoundBy::Name {
            state.named += 1;
        }
        if !state.wants(rank) {
            return;
        }
        state.waiting.push((rank, item, line));
        if state.waiting.len() >= 2 * MAX_SEARCH_RESULTS {
            state.prune();
        }
        self.changed.notify_all();
    }

    /// Whether so many results were found by name that no others can be shown.
    pub(crate) fn is_full(&self) -> bool {
        self.lock().named >= MAX_SEARCH_RESULTS
    }

    /// Says that no more results come.
    pub(crate) fn finish(&self) {
        self.lock().finished = true;
        self.changed.notify_all();
    }

    /// Passes the results to `send` in batches, the newest of each first, until the search
    /// finished or `send` returns `false`.
    pub(crate) fn deliver(&self, sizes: IconSizes, send: impl Fn(Vec<Item>) -> bool) {
        loop {
            let begun = Instant::now();
            let mut waiting = {
                let mut state = self.lock();
                while state.waiting.is_empty() {
                    if state.finished {
                        return;
                    }
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                state.prune();
                std::mem::take(&mut state.waiting).into_iter()
            };
            let mut batch = Vec::new();
            for (rank, item, line) in waiting.by_ref() {
                {
                    let mut state = self.lock();
                    if !state.wants(rank) {
                        continue;
                    }
                    state.best.push(Reverse(rank));
                    if state.best.len() > MAX_SEARCH_RESULTS {
                        state.best.pop();
                    }
                }
                batch.push(Item {
                    matching_line: line,
                    ..item_from_search_item(item, sizes)
                });
                if begun.elapsed() >= BATCH_INTERVAL {
                    break;
                }
            }
            if !batch.is_empty() && !send(batch) {
                return;
            }
            let mut state = self.lock();
            state.waiting.extend(waiting);
            // Let more results gather, unless these were the last.
            while !state.finished
                && let Some(left) = BATCH_INTERVAL.checked_sub(begun.elapsed())
            {
                state = self
                    .changed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::path::Path;
    use std::thread;

    /// A result for the file `name`, changed `age` seconds after a fixed time.
    fn hit(dir: &Path, name: &str, age: u64) -> SearchItem {
        let path = dir.join(name);
        fs::write(&path, "text").unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + age);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        SearchItem::Path(path, name.to_string(), metadata)
    }

    #[test]
    fn results_are_delivered_while_the_search_goes_on() {
        const HITS: u64 = 180;
        let dir = tempfile::tempdir().unwrap();
        let feed = SearchFeed::default();
        for age in 0..HITS {
            feed.push(
                hit(dir.path(), &format!("note-{age}.txt"), age),
                None,
                FoundBy::Name,
            );
        }
        let (sender, batches) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| feed.deliver(IconSizes::default(), |batch| sender.send(batch).is_ok()));
            let mut names = Vec::new();
            while names.len() < HITS as usize {
                let batch = batches
                    .recv_timeout(Duration::from_secs(10))
                    .expect("results must not wait for the search to finish");
                names.extend(batch.into_iter().map(|item| item.name));
            }
            assert_eq!(names[0], "note-179.txt", "the newest come first");
            names.sort();
            names.dedup();
            assert_eq!(names.len(), HITS as usize);
            feed.finish();
        });
        assert!(batches.try_recv().is_err());
    }

    #[test]
    fn results_found_by_name_displace_those_found_by_contents() {
        let dir = tempfile::tempdir().unwrap();
        let feed = SearchFeed::default();
        for age in 0..150 {
            feed.push(
                hit(dir.path(), &format!("c{age}"), 500 + age),
                None,
                FoundBy::Contents,
            );
            feed.push(
                hit(dir.path(), &format!("n{age}"), age),
                None,
                FoundBy::Name,
            );
        }
        assert!(!feed.is_full());
        feed.finish();
        let shown = Mutex::new(Vec::new());
        feed.deliver(IconSizes::default(), |batch| {
            shown.lock().unwrap().extend(batch);
            true
        });
        let shown = shown.into_inner().unwrap();
        assert_eq!(shown.len(), MAX_SEARCH_RESULTS);
        let by_name = shown.iter().filter(|item| item.name.starts_with('n'));
        assert_eq!(by_name.count(), 150);
        assert!(shown.iter().any(|item| item.name == "c149"));
    }

    #[test]
    fn only_results_that_can_be_shown_become_items() {
        const HITS: u64 = 1_000;
        let dir = tempfile::tempdir().unwrap();
        let feed = SearchFeed::default();
        for age in 0..HITS {
            feed.push(hit(dir.path(), &format!("{age}"), age), None, FoundBy::Name);
        }
        assert!(feed.lock().waiting.len() < 2 * MAX_SEARCH_RESULTS);
        // Too old to be shown beside the ones above
        feed.finish();
        let shown = Mutex::new(Vec::new());
        feed.deliver(IconSizes::default(), |batch| {
            shown.lock().unwrap().extend(batch);
            true
        });
        feed.push(hit(dir.path(), "old", 5), None, FoundBy::Name);
        assert!(feed.is_full());
        feed.push(hit(dir.path(), "new", 9_999), None, FoundBy::Contents);
        assert!(feed.lock().waiting.is_empty());

        let mut shown: Vec<u64> = shown
            .into_inner()
            .unwrap()
            .iter()
            .map(|item| item.name.parse().unwrap())
            .collect();
        shown.sort_unstable();
        assert_eq!(shown, Vec::from_iter(800..HITS));
    }
}
