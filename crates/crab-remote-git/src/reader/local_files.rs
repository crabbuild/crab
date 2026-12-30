use std::collections::BTreeMap;
use std::ops::Range;

use object_store::path::Path as ObjectPath;

use super::RemoteGitReader;

// All packs of a small repository take a few requests at once. Read when they are needed,
// they take some for every file that somebody opens.
const SMALL_PACKS_BYTES: u64 = 32 * 1024 * 1024;
const SMALL_PACKS_OBJECTS: usize = 8;

impl RemoteGitReader {
    /// Name what is worth a local copy as a whole: the object index, and the packs of a
    /// small repository.
    pub(crate) fn local_files(&self) -> Vec<(ObjectPath, Range<u64>)> {
        let index = self.object_index.iter();
        let index = index.map(|index| (index.body_path().clone(), 0..index.body_bytes()));
        index.chain(self.small_packs()).collect()
    }

    /// Ranges that hold all packs, unless there are too many or too large ones.
    fn small_packs(&self) -> BTreeMap<ObjectPath, Range<u64>> {
        let mut ranges = BTreeMap::<ObjectPath, Range<u64>>::new();
        for pack in self.inventory.packs() {
            let source = self.pack_source(&pack.pack_id);
            if source.is_some_and(|source| source.pack.is_some()) {
                continue;
            }
            let Ok((path, range)) = self.pack_path_range(&pack.pack_id, 0, pack.pack_size) else {
                continue;
            };
            let whole = ranges.entry(path).or_insert_with(|| range.clone());
            *whole = whole.start.min(range.start)..whole.end.max(range.end);
            if ranges.len() > SMALL_PACKS_OBJECTS {
                return BTreeMap::new();
            }
        }
        let bytes = ranges.values().map(|range| range.end - range.start);
        if bytes.sum::<u64>() > SMALL_PACKS_BYTES {
            ranges.clear();
        }
        ranges
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crab_xet::hash::MerkleHash;
    use object_store::memory::InMemory;

    use super::super::{GitPackInventoryEntry, ReaderLimits, Store};
    use super::*;
    use crate::{RemoteGitRuntime, RepositoryIdentity};

    const MIB: u64 = 1024 * 1024;

    fn copied_packs(sizes: &[u64]) -> usize {
        let packs = sizes.iter().zip(0_u64..).map(|(size, number)| {
            let id = blake3::hash(&number.to_le_bytes()).to_hex();
            GitPackInventoryEntry {
                pack_id: MerkleHash::from_hex(id.as_str()).unwrap(),
                object_count: 1,
                pack_size: *size,
            }
        });
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            packs,
            ReaderLimits::default(),
            Arc::new(RemoteGitRuntime::default()),
            RepositoryIdentity::new("provider", "local-files", 1).unwrap(),
            1,
        );
        reader.unwrap().local_files().len()
    }

    #[test]
    fn only_a_small_repository_has_its_packs_copied() {
        let copied = [&[4 * MIB; 8][..], &[MIB; 9], &[17 * MIB; 2]].map(copied_packs);
        assert_eq!(copied, [8, 0, 0]);
    }
}
