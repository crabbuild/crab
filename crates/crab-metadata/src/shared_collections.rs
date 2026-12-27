//! Collections whose copies share what neither of them changed.
//!
//! Each push continues the captured state of its repository with a copy that knows a
//! little more. A copy must not cost more with every push before it.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, OnceLock};

/// Parts of a map that copies share one by one.
const PARTS: usize = 64;

/// A list that only grows.
#[derive(Clone, Debug)]
pub struct SharedList<T> {
    runs: Vec<Arc<[T]>>,
    /// All items in one piece, once a reader needed them so.
    joined: OnceLock<Arc<[T]>>,
}

impl<T: Clone> SharedList<T> {
    /// Add an item behind the others.
    pub fn push(&mut self, item: T) {
        self.extend([item]);
    }

    /// Count the items.
    #[must_use]
    pub fn len(&self) -> usize {
        self.runs.iter().map(|run| run.len()).sum()
    }

    /// Return whether the list has no item.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The item at a position, counted from zero.
    #[must_use]
    pub fn get(&self, mut position: usize) -> Option<&T> {
        for run in &self.runs {
            match run.get(position) {
                Some(item) => return Some(item),
                None => position -= run.len(),
            }
        }
        None
    }

    /// List the items in their order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + Clone {
        self.runs.iter().flat_map(|run| run.iter())
    }

    /// All items in one piece. The first call may copy them.
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        match self.runs.as_slice() {
            [] => &[],
            [run] => run,
            _ => self.joined.get_or_init(|| self.iter().cloned().collect()),
        }
    }
}

impl<T> Default for SharedList<T> {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            joined: OnceLock::new(),
        }
    }
}

impl<T: Clone> Extend<T> for SharedList<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, items: I) {
        let added = items.into_iter().collect::<Vec<_>>();
        if !added.is_empty() {
            let run = with_short_runs(&mut self.runs, added);
            self.runs.push(run.into());
            self.joined = OnceLock::new();
        }
    }
}

impl<T: Clone> FromIterator<T> for SharedList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        let mut list = Self::default();
        list.extend(items);
        list
    }
}

/// Take the last runs that are short beside `added` and put their items before it.
///
/// So each run stays at least twice as long as the next one. There are few of them, and
/// adding items rarely copies the long ones.
fn with_short_runs<T: Clone>(runs: &mut Vec<Arc<[T]>>, added: Vec<T>) -> Vec<T> {
    let mut length = added.len();
    let short = runs.iter().rev().take_while(|run| {
        let is_short = run.len() < length.saturating_mul(2);
        length = length.saturating_add(run.len());
        is_short
    });
    let short = runs.split_off(runs.len() - short.count());
    if short.is_empty() {
        return added;
    }
    let count = short.iter().map(|run| run.len()).sum::<usize>();
    let mut items = Vec::with_capacity(count + added.len());
    for run in &short {
        items.extend_from_slice(run);
    }
    items.extend(added);
    items
}

/// Rows that only grow in number, each with a key that several can have.
#[derive(Clone, Debug)]
pub struct SharedRows<K, V> {
    /// Each run is sorted.
    runs: Vec<Arc<[(K, V)]>>,
}

impl<K: Copy + Ord, V: Copy + Ord> SharedRows<K, V> {
    /// Add rows. Equal ones may become one.
    pub fn add(&mut self, rows: Vec<(K, V)>) {
        if rows.is_empty() {
            return;
        }
        let mut rows = with_short_runs(&mut self.runs, rows);
        // The stable sort merges runs that are already in order.
        rows.sort();
        rows.dedup();
        self.runs.push(rows.into());
    }

    /// The values of a key in descending order, if every addition brought greater
    /// ones than those before it.
    pub fn of(&self, key: &K) -> impl Iterator<Item = &V> {
        let runs = self.runs.iter().rev().flat_map(move |run| {
            let end = run.partition_point(|(held, _)| held <= key);
            let rows = run.get(..end).unwrap_or_default().iter().rev();
            rows.take_while(move |(held, _)| held == key)
        });
        runs.map(|(_, value)| value)
    }
}

impl<K, V> Default for SharedRows<K, V> {
    fn default() -> Self {
        Self { runs: Vec::new() }
    }
}

/// A map with evenly spread keys, such as hashes.
#[derive(Clone, Debug)]
pub struct SharedMap<K, V> {
    /// Entries by the first byte of their key, or nothing before the first entry.
    parts: Vec<Arc<HashMap<K, V>>>,
    len: usize,
}

impl<K: AsRef<[u8]> + Eq + Hash, V> SharedMap<K, V> {
    /// Count the entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Return whether the map has no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The value of a key.
    #[must_use]
    pub fn get(&self, key: &K) -> Option<&V> {
        self.parts.get(part(key))?.get(key)
    }

    /// Return whether the map has a key.
    #[must_use]
    pub fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    /// List the entries in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.parts.iter().flat_map(|part| part.iter())
    }

    /// List the keys in no particular order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(key, _)| key)
    }

    /// List the values in no particular order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }
}

impl<K: AsRef<[u8]> + Clone + Eq + Hash, V: Clone> SharedMap<K, V> {
    /// Set the value of a key and return its former one.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if self.parts.is_empty() {
            self.parts = vec![Arc::default(); PARTS];
        }
        let former = Arc::make_mut(&mut self.parts[part(&key)]).insert(key, value);
        self.len += usize::from(former.is_none());
        former
    }

    /// Drop a key and return its value.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let part = self.parts.get_mut(part(key))?;
        if !part.contains_key(key) {
            return None;
        }
        self.len -= 1;
        Arc::make_mut(part).remove(key)
    }
}

impl<K, V> Default for SharedMap<K, V> {
    fn default() -> Self {
        Self {
            parts: Vec::new(),
            len: 0,
        }
    }
}

impl<K: AsRef<[u8]> + Clone + Eq + Hash, V: Clone> FromIterator<(K, V)> for SharedMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        let mut map = Self::default();
        for (key, value) in entries {
            map.insert(key, value);
        }
        map
    }
}

fn part(key: &impl AsRef<[u8]>) -> usize {
    let first = key.as_ref().first().copied().unwrap_or_default();
    usize::from(first) % PARTS
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_list_has_every_item_at_its_place(added in prop::collection::vec(0..9_usize, 0..60)) {
            let (mut list, mut expected) = (SharedList::default(), Vec::new());
            let mut copies = Vec::new();
            for count in added {
                copies.push((list.clone(), expected.clone()));
                let items = expected.len()..expected.len() + count;
                list.extend(items.clone());
                expected.extend(items);
                if count == 8 {
                    // A list that was read as one piece can grow further.
                    prop_assert_eq!(list.as_slice(), &expected);
                }
            }
            copies.push((list, expected));
            for (list, expected) in copies {
                prop_assert_eq!(list.len(), expected.len());
                prop_assert_eq!(list.is_empty(), expected.is_empty());
                prop_assert!(list.iter().eq(&expected));
                prop_assert!(list.iter().rev().eq(expected.iter().rev()));
                let mut places = 0..expected.len() + 9;
                prop_assert!(places.all(|place| list.get(place) == expected.get(place)));
                prop_assert_eq!(list.as_slice(), &expected);
            }
        }

        #[test]
        fn a_map_equals_a_plain_one_and_its_copies_stay(
            changes in prop::collection::vec((any::<[u8; 2]>(), any::<Option<u8>>()), 0..400),
        ) {
            // Few keys, so that changes meet each other.
            let changes = changes.iter().map(|(key, value)| ([key[0] % 80, key[1] % 2], *value));
            let (mut map, mut plain) = (SharedMap::default(), HashMap::new());
            let mut copies = Vec::new();
            for (key, value) in changes {
                copies.push((map.clone(), plain.clone()));
                let former = match value {
                    Some(value) => (map.insert(key, value), plain.insert(key, value)),
                    None => (map.remove(&key), plain.remove(&key)),
                };
                prop_assert_eq!(former.0, former.1);
            }
            copies.push((map, plain));
            for (map, plain) in copies {
                prop_assert_eq!(map.len(), plain.len());
                prop_assert_eq!(map.iter().collect::<HashMap<_, _>>(), plain.iter().collect());
                prop_assert!(plain.iter().all(|(key, value)| map.get(key) == Some(value)));
            }
        }
    }

    #[test]
    fn rows_name_every_value_of_a_key_with_the_newest_first() {
        let (mut rows, mut expected) = (SharedRows::default(), HashMap::<_, Vec<_>>::new());
        let mut copies = Vec::new();
        for value in 0..500_u32 {
            copies.push((rows.clone(), expected.clone()));
            // Sizes vary, and every addition shares some keys with others.
            let keys = (0..value % 7).map(|key| (value * 5 + key * 11) % 900);
            for key in keys.clone() {
                expected.entry(key).or_default().insert(0, value);
            }
            rows.add(keys.map(|key| (key, value)).collect());
        }
        copies.push((rows, expected));
        for (rows, expected) in copies {
            for key in 0..901 {
                let values = rows.of(&key).copied().collect::<Vec<_>>();
                assert_eq!(values, expected.get(&key).cloned().unwrap_or_default());
            }
        }
    }

    #[test]
    fn adding_rows_keeps_few_runs_and_shares_the_long_ones() {
        let mut rows = SharedRows::default();
        let (mut added, mut copied) = (0, 0);
        for value in 0..4_096_u32 {
            // Sizes that fall from one addition to the next never collide exactly.
            let count = 64 - value % 64;
            let mut next = rows.clone();
            next.add((0..count).map(|key| (key * 7_919 % 1_009, value)).collect());
            added += count as usize;
            let is_kept = |run: &&Arc<[_]>| rows.runs.iter().any(|kept| Arc::ptr_eq(kept, run));
            let new = next.runs.iter().filter(|run| !is_kept(run));
            copied += new.map(|run| run.len()).sum::<usize>();
            rows = next;
        }
        let lengths = rows.runs.iter().map(|run| run.len()).collect::<Vec<_>>();
        assert_eq!(lengths.iter().sum::<usize>(), added);
        assert!(lengths.windows(2).all(|pair| pair[0] >= 2 * pair[1]));
        assert!(copied < 20 * added, "copied {copied} rows for {added}");
    }

    #[test]
    fn a_changed_copy_of_a_map_shares_all_other_parts() {
        let before = (0..10_000_u32)
            .map(|number| (*blake3::hash(&number.to_le_bytes()).as_bytes(), number))
            .collect::<SharedMap<_, _>>();
        let mut after = before.clone();
        after.insert([7; 32], 0);
        let parts = before.parts.iter().zip(&after.parts);
        let changed = parts.filter(|(before, after)| !Arc::ptr_eq(before, after));
        assert_eq!(changed.count(), 1);
    }
}
