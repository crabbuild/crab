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
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn eviction_is_byte_and_entry_bounded() {
        let mut cache = BoundedLru::new(2, 5);
        assert_eq!(cache.insert(1, "one", 3), 0);
        assert_eq!(cache.insert(2, "two", 2), 0);
        assert_eq!(cache.get(&1), Some("one"));
        assert_eq!(cache.insert(3, "three", 2), 1);
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.resident_bytes(), 5);
    }

    #[test]
    fn zero_capacity_disables_cache() {
        let mut cache = BoundedLru::new(0, 0);
        assert_eq!(cache.insert(1, "one", 1), 0);
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.resident_bytes(), 0);
    }

    #[derive(Debug, Clone)]
    enum Operation {
        Get(u8),
        Insert(u8, usize),
        Remove(u8),
        Clear,
    }

    /// Reference LRU: the least recently touched entry is evicted first.
    #[derive(Default)]
    struct Model {
        entries: Vec<(u8, u32, usize)>,
    }

    impl Model {
        fn touch(&mut self, key: u8) -> Option<(u8, u32, usize)> {
            let position = self.entries.iter().position(|entry| entry.0 == key)?;
            Some(self.entries.remove(position))
        }

        fn bytes(&self) -> usize {
            self.entries.iter().map(|entry| entry.2).sum()
        }
    }

    fn operation() -> impl Strategy<Value = Operation> {
        prop_oneof![
            (0u8..12).prop_map(Operation::Get),
            (0u8..12, 0usize..8).prop_map(|(key, bytes)| Operation::Insert(key, bytes)),
            (0u8..12).prop_map(Operation::Remove),
            Just(Operation::Clear),
        ]
    }

    proptest! {
        #[test]
        fn recency_index_matches_reference_lru(
            max_entries in 0usize..6,
            max_bytes in 0usize..16,
            operations in prop::collection::vec(operation(), 0..200),
        ) {
            let mut cache = BoundedLru::new(max_entries, max_bytes);
            let mut model = Model::default();
            for (value, operation) in (0u32..).zip(operations) {
                match operation {
                    Operation::Get(key) => {
                        let expected = model.touch(key).map(|entry| {
                            model.entries.push(entry);
                            entry.1
                        });
                        prop_assert_eq!(cache.get(&key), expected);
                    }
                    Operation::Insert(key, bytes) => {
                        let mut expected = 0;
                        if max_entries > 0 && max_bytes > 0 && bytes <= max_bytes {
                            model.touch(key);
                            model.entries.push((key, value, bytes));
                            while model.entries.len() > max_entries || model.bytes() > max_bytes {
                                model.entries.remove(0);
                                expected += 1;
                            }
                        }
                        prop_assert_eq!(cache.insert(key, value, bytes), expected);
                    }
                    Operation::Remove(key) => {
                        let expected = model.touch(key).map(|entry| entry.1);
                        prop_assert_eq!(cache.remove(&key), expected);
                    }
                    Operation::Clear => {
                        prop_assert_eq!(cache.clear(), model.entries.len());
                        model.entries.clear();
                    }
                }
                prop_assert_eq!(cache.len(), model.entries.len());
                prop_assert_eq!(cache.recency.len(), model.entries.len());
                prop_assert_eq!(cache.resident_bytes(), model.bytes());
            }
        }
    }
}
