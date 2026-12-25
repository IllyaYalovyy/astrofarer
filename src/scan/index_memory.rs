//! The memory that the indexes of all searches may use together.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::tree_index::Walk;
use crate::config::DEFAULT_SEARCH_MEMORY_MB;

/// Limits the memory of indexes, and keeps those of earlier searches while there is room.
pub(super) struct IndexMemory {
    limit: AtomicUsize,
    used: AtomicUsize,
    /// The latest index of each folder searched before, the oldest first.
    retained: Mutex<VecDeque<Arc<Walk>>>,
}

/// The memory shared by all searches of the process.
pub(super) static SHARED: IndexMemory = IndexMemory::new((DEFAULT_SEARCH_MEMORY_MB as usize) << 20);

/// Sets how many megabytes the indexes of all searches may use together. Folders that do
/// not fit are listed again by each search instead.
pub fn set_index_memory(megabytes: u16) {
    SHARED.set_limit(usize::from(megabytes) << 20);
}

/// Bytes that the indexes of all searches may use together.
#[cfg(test)]
pub(crate) fn index_memory_limit() -> usize {
    SHARED.limit.load(Ordering::Relaxed)
}

impl IndexMemory {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit),
            used: AtomicUsize::new(0),
            retained: Mutex::new(VecDeque::new()),
        }
    }

    pub(super) fn set_limit(&self, bytes: usize) {
        self.limit.store(bytes, Ordering::Relaxed);
        while self.used() > bytes && self.forget_oldest() {}
    }

    pub(super) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// Reserves `bytes`, for which earlier indexes may be dropped. `None` if there is not
    /// enough room even so.
    pub(super) fn reserve(&'static self, bytes: usize) -> Option<Reserved> {
        if let Some(reserved) = self.reserve_free(bytes) {
            return Some(reserved);
        }
        // Held until there is room: another thread may be dropping the last index, whose
        // memory is free only after that.
        let mut retained = self.retained();
        loop {
            if let Some(reserved) = self.reserve_free(bytes) {
                return Some(reserved);
            }
            drop(retained.pop_front()?);
        }
    }

    /// Reserves `bytes` if they are free.
    fn reserve_free(&'static self, bytes: usize) -> Option<Reserved> {
        let limit = self.limit.load(Ordering::Relaxed);
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&used| used <= limit)
            })
            .ok()?;
        Some(Reserved {
            memory: self,
            bytes,
        })
    }

    fn retained(&self) -> std::sync::MutexGuard<'_, VecDeque<Arc<Walk>>> {
        self.retained.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn forget_oldest(&self) -> bool {
        let oldest = self.retained().pop_front();
        oldest.is_some()
    }

    /// Finds a retained index.
    pub(super) fn find(&self, is_wanted: impl Fn(&Walk) -> bool) -> Option<Arc<Walk>> {
        let retained = self.retained();
        retained.iter().find(|walk| is_wanted(walk)).cloned()
    }

    /// Keeps `walk` in place of an older index of the same folder, unless that one is of
    /// more use.
    pub(super) fn retain(&self, walk: &Arc<Walk>) {
        let mut retained = self.retained();
        let replaced = match retained.iter().position(|old| old.is_like(walk)) {
            Some(old) if !walk.supersedes(&retained[old]) => return,
            Some(old) => retained.remove(old),
            None => None,
        };
        retained.push_back(walk.clone());
        drop(retained);
        drop(replaced);
    }
}

/// Memory of an index, given back when this is dropped.
pub(super) struct Reserved {
    memory: &'static IndexMemory,
    bytes: usize,
}

impl Reserved {
    /// Gives back `bytes` of it.
    pub(super) fn release(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        self.memory.used.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Takes over what `other` reserved.
    pub(super) fn absorb(&mut self, mut other: Self) {
        self.bytes += std::mem::take(&mut other.bytes);
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.release(self.bytes);
    }
}
