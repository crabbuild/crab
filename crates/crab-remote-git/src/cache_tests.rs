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
