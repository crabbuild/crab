use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

// Exact least-recently-used map bounded by entry count and resident bytes.
// Runtime caches hold their mutex across every call, so eviction uses a
// recency index: a linear scan per insert into a full cache would serialize
// concurrent object reads behind one lock.
pub(crate) struct BoundedLru<K, V> {
    entries: HashMap<K, CacheEntry<V>>,
    // Exactly one record per entry, keyed by its unique `touched` tick.
    recency: BTreeMap<u64, K>,
    max_entries: usize,
    max_bytes: usize,
    resident_bytes: usize,
    clock: u64,
}

struct CacheEntry<V> {
    value: V,
    bytes: usize,
    touched: u64,
}

impl<K, V> BoundedLru<K, V>
where
    K: Clone + Eq + Hash,
    V: Clone,
{
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            recency: BTreeMap::new(),
            max_entries,
            max_bytes,
            resident_bytes: 0,
            clock: 0,
        }
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<V> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        let previous = std::mem::replace(&mut entry.touched, self.clock);
        if let Some(key) = self.recency.remove(&previous) {
            self.recency.insert(self.clock, key);
        }
        Some(entry.value.clone())
    }

    pub(crate) fn insert(&mut self, key: K, value: V, bytes: usize) -> usize {
        if self.max_entries == 0 || self.max_bytes == 0 || bytes > self.max_bytes {
            return 0;
        }
        self.clock = self.clock.wrapping_add(1);
        if let Some(replaced) = self.entries.remove(&key) {
            self.resident_bytes = self.resident_bytes.saturating_sub(replaced.bytes);
            self.recency.remove(&replaced.touched);
        }
        self.resident_bytes = self.resident_bytes.saturating_add(bytes);
        self.recency.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            CacheEntry {
                value,
                bytes,
                touched: self.clock,
            },
        );

        let mut evicted = 0;
        while self.entries.len() > self.max_entries || self.resident_bytes > self.max_bytes {
            let Some((_, oldest)) = self.recency.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.resident_bytes = self.resident_bytes.saturating_sub(entry.bytes);
                evicted += 1;
            }
        }
        evicted
    }

    pub(crate) fn remove(&mut self, key: &K) -> Option<V> {
        let entry = self.entries.remove(key)?;
        self.recency.remove(&entry.touched);
        self.resident_bytes = self.resident_bytes.saturating_sub(entry.bytes);
        Some(entry.value)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear(&mut self) -> usize {
        let evicted = self.entries.len();
        self.entries = HashMap::new();
        self.recency = BTreeMap::new();
        self.resident_bytes = 0;
        evicted
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
