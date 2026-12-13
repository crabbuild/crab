//! Bounded read-lease pool for protocol adapters without an open/close lifecycle.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tracing::warn;

use crate::engine::VfsReadLease;

/// Bounded LRU pool for VFS read leases keyed by protocol file id.
pub struct ReadLeasePool {
    state: Mutex<ReadLeasePoolState>,
    max_entries: usize,
    max_estimated_bytes: usize,
}

struct ReadLeasePoolState {
    entries: HashMap<u64, PooledReadLease>,
    estimated_bytes: usize,
    access_clock: u64,
    temporary_overflows: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    stale_retries: u64,
}

struct PooledReadLease {
    identity: Arc<()>,
    lease: VfsReadLease,
    pin_count: u32,
    last_access: u64,
    estimated_bytes: usize,
}

/// Read lease pinned for one in-flight protocol operation.
pub struct ReadLeasePin {
    key: u64,
    identity: Arc<()>,
    lease: VfsReadLease,
    pool: Arc<ReadLeasePool>,
}

impl ReadLeasePool {
    pub fn new(max_entries: usize, max_estimated_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ReadLeasePoolState {
                entries: HashMap::new(),
                estimated_bytes: 0,
                access_clock: 0,
                temporary_overflows: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                stale_retries: 0,
            }),
            max_entries: max_entries.max(1),
            max_estimated_bytes: max_estimated_bytes.max(1),
        })
    }

    pub fn pin(self: &Arc<Self>, key: u64) -> Option<ReadLeasePin> {
        let mut state = self.lock_state();
        let last_access = state.next_access();
        let Some(entry) = state.entries.get_mut(&key) else {
            state.misses = state.misses.saturating_add(1);
            return None;
        };
        entry.pin_count = entry.pin_count.saturating_add(1);
        entry.last_access = last_access;
        let lease = entry.lease.clone();
        let identity = Arc::clone(&entry.identity);
        state.hits = state.hits.saturating_add(1);
        Some(ReadLeasePin {
            key,
            identity,
            lease,
            pool: Arc::clone(self),
        })
    }

    pub fn insert_and_pin(self: &Arc<Self>, key: u64, lease: VfsReadLease) -> ReadLeasePin {
        let mut state = self.lock_state();
        let identity = state
            .entries
            .get(&key)
            .map_or_else(|| Arc::new(()), |entry| Arc::clone(&entry.identity));
        let estimated_bytes = lease.estimated_bytes();
        let last_access = state.next_access();

        if let Some(previous_estimated_bytes) = state.entries.get_mut(&key).map(|entry| {
            let previous_estimated_bytes = entry.estimated_bytes;
            entry.lease = lease.clone();
            entry.pin_count = entry.pin_count.saturating_add(1);
            entry.last_access = last_access;
            entry.estimated_bytes = estimated_bytes;
            previous_estimated_bytes
        }) {
            state.estimated_bytes = state
                .estimated_bytes
                .saturating_sub(previous_estimated_bytes)
                .saturating_add(estimated_bytes);
        } else {
            state.estimated_bytes = state.estimated_bytes.saturating_add(estimated_bytes);
            state.entries.insert(
                key,
                PooledReadLease {
                    identity: Arc::clone(&identity),
                    lease: lease.clone(),
                    pin_count: 1,
                    last_access,
                    estimated_bytes,
                },
            );
        }

        state.shrink_unpinned(self.max_entries, self.max_estimated_bytes, Some(key));
        ReadLeasePin {
            key,
            identity,
            lease,
            pool: Arc::clone(self),
        }
    }

    pub fn evict(&self, key: u64) {
        let mut state = self.lock_state();
        state.remove_entry(key);
    }

    pub fn invalidate_all(&self) {
        let mut state = self.lock_state();
        let removed = state.entries.len() as u64;
        state.entries.clear();
        state.estimated_bytes = 0;
        state.evictions = state.evictions.saturating_add(removed);
    }

    #[cfg(feature = "nfs")]
    pub fn evict_many<I>(&self, keys: I)
    where
        I: IntoIterator<Item = u64>,
    {
        let mut state = self.lock_state();
        for key in keys {
            state.remove_entry(key);
        }
    }

    pub fn record_stale_retry(&self) {
        let mut state = self.lock_state();
        state.stale_retries = state.stale_retries.saturating_add(1);
    }

    fn unpin(&self, key: u64, identity: &Arc<()>) {
        let mut state = self.lock_state();
        // Invalidation can retire a pinned entry and reuse its file ID. Only
        // pins from this entry's lifetime may release its eviction protection.
        if let Some(entry) = state.entries.get_mut(&key)
            && Arc::ptr_eq(&entry.identity, identity)
        {
            entry.pin_count = entry.pin_count.saturating_sub(1);
        }
        state.shrink_unpinned(self.max_entries, self.max_estimated_bytes, None);
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ReadLeasePoolState> {
        self.state.lock().unwrap_or_else(|error| {
            warn!("read lease pool mutex was poisoned; recovering");
            error.into_inner()
        })
    }

    pub fn snapshot(&self) -> ReadLeasePoolSnapshot {
        let state = self.lock_state();
        let pinned_entries = state
            .entries
            .values()
            .filter(|entry| entry.pin_count > 0)
            .count();
        let active_pins = state
            .entries
            .values()
            .map(|entry| u64::from(entry.pin_count))
            .sum();
        ReadLeasePoolSnapshot {
            entries: state.entries.len(),
            max_entries: self.max_entries,
            estimated_bytes: state.estimated_bytes,
            max_estimated_bytes: self.max_estimated_bytes,
            pinned_entries,
            active_pins,
            temporary_overflows: state.temporary_overflows,
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
            stale_retries: state.stale_retries,
        }
    }

    #[cfg(test)]
    fn contains(&self, key: u64) -> bool {
        self.lock_state().entries.contains_key(&key)
    }
}

impl ReadLeasePin {
    pub fn lease(&self) -> &VfsReadLease {
        &self.lease
    }
}

impl Drop for ReadLeasePin {
    fn drop(&mut self) {
        self.pool.unpin(self.key, &self.identity);
    }
}

impl ReadLeasePoolState {
    fn next_access(&mut self) -> u64 {
        self.access_clock = self.access_clock.saturating_add(1);
        self.access_clock
    }

    fn remove_entry(&mut self, key: u64) {
        if let Some(entry) = self.entries.remove(&key) {
            self.estimated_bytes = self.estimated_bytes.saturating_sub(entry.estimated_bytes);
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    fn shrink_unpinned(
        &mut self,
        max_entries: usize,
        max_estimated_bytes: usize,
        protected: Option<u64>,
    ) {
        loop {
            let over_budget =
                self.entries.len() > max_entries || self.estimated_bytes > max_estimated_bytes;
            if !over_budget {
                return;
            }

            if self.entries.len() == 1 && self.estimated_bytes > max_estimated_bytes {
                // One lease can exceed the byte budget by itself. Keep it rather
                // than turning every unpin into a guaranteed cache miss.
                return;
            }

            let Some(evict_key) = self
                .entries
                .iter()
                .filter(|(key, entry)| Some(**key) != protected && entry.pin_count == 0)
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(key, _)| *key)
            else {
                self.temporary_overflows = self.temporary_overflows.saturating_add(1);
                return;
            };

            self.remove_entry(evict_key);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLeasePoolSnapshot {
    pub entries: usize,
    pub max_entries: usize,
    pub estimated_bytes: usize,
    pub max_estimated_bytes: usize,
    pub pinned_entries: usize,
    pub active_pins: u64,
    pub temporary_overflows: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub stale_retries: u64,
}

#[cfg(test)]
#[path = "read_lease_pool_tests.rs"]
mod tests;
