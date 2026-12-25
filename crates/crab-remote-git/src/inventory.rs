//! The packs of one repository state, where their bytes are and what they hold.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use crab_metadata::git_object_locator::GitPackInventoryEntry;
use crab_xet::hash::MerkleHash;

use crate::reader::RemoteGitPackSource;
use crate::{Error, RepositoryStateError, Result};

/// The immutable packs of one repository state and where their bytes are.
///
/// A push adds one pack to thousands. The next state copies the previous
/// inventory, which shares its sources and object lists, and adds that pack.
#[derive(Clone, Default)]
pub struct PackInventory {
    entries: HashMap<MerkleHash, GitPackInventoryEntry>,
    sources: HashMap<MerkleHash, Arc<RemoteGitPackSource>>,
    preferred: Option<HashMap<MerkleHash, GitPackInventoryEntry>>,
    /// Packs that may hold objects without a recorded placement.
    unlisted: HashMap<MerkleHash, GitPackInventoryEntry>,
    objects: ObjectDirectory,
}

impl PackInventory {
    /// Add a pack of this state, read through `source` or from its canonical key.
    ///
    /// A pack that the inventory already names is an error.
    pub fn add(
        &mut self,
        pack: GitPackInventoryEntry,
        source: Option<RemoteGitPackSource>,
    ) -> Result<()> {
        match self.entries.entry(pack.pack_id) {
            Entry::Vacant(entry) => entry.insert(pack),
            Entry::Occupied(_) => return Err(state_error(RepositoryStateError::DuplicatePack)),
        };
        self.unlisted.insert(pack.pack_id, pack);
        source.map_or(Ok(()), |source| self.bind(&pack.pack_id, source))
    }

    /// Read a pack of this inventory through another authenticated source.
    pub fn bind(&mut self, pack_id: &MerkleHash, source: RemoteGitPackSource) -> Result<()> {
        if self.entries.get(pack_id).map(|pack| pack.pack_size) != Some(source.pack_size()) {
            return Err(state_error(RepositoryStateError::InconsistentGeneration));
        }
        self.sources.insert(*pack_id, Arc::new(source));
        Ok(())
    }

    /// Search these packs of the inventory before all others.
    ///
    /// Naming no pack is distinct from never calling this. A reader with a
    /// covering catalog takes the named packs as everything the catalog lacks.
    pub fn prefer(&mut self, packs: impl IntoIterator<Item = MerkleHash>) -> Result<()> {
        let preferred = self.preferred.get_or_insert_default();
        for pack_id in packs {
            let Some(pack) = self.entries.get(&pack_id) else {
                return Err(state_error(RepositoryStateError::InconsistentGeneration));
            };
            preferred.insert(pack_id, *pack);
        }
        Ok(())
    }

    /// Record authenticated placements of some objects in packs of the inventory.
    ///
    /// A placement selects an index to read. It never authorizes a request and
    /// its absence does not prove that an object is absent.
    pub fn place(
        &mut self,
        objects: impl IntoIterator<Item = ([u8; 20], MerkleHash)>,
    ) -> Result<()> {
        self.objects.add(&self.entries, objects)
    }

    /// Record every object of packs in the inventory.
    ///
    /// Lookups of other objects never read a listed pack, so its list must be
    /// complete. One that does not match the pack's object count is an error.
    pub fn list(
        &mut self,
        packs: impl IntoIterator<Item = (MerkleHash, Vec<[u8; 20]>)>,
    ) -> Result<()> {
        let mut placements = Vec::new();
        for (pack_id, objects) in packs {
            let count = self.entries.get(&pack_id).map(|pack| pack.object_count);
            if count != Some(objects.len() as u64) {
                return Err(state_error(RepositoryStateError::InconsistentGeneration));
            }
            // Two sources can hold one pack, whose objects are the same in both.
            if self.unlisted.remove(&pack_id).is_some() {
                placements.extend(objects.into_iter().map(|oid| (oid, pack_id)));
            }
        }
        self.place(placements)
    }

    /// Return how many packs this state has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return whether this state has no pack.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return whether the inventory names this pack.
    #[must_use]
    pub fn contains(&self, pack_id: &MerkleHash) -> bool {
        self.entries.contains_key(pack_id)
    }

    pub(crate) fn from_entries(entries: HashMap<MerkleHash, GitPackInventoryEntry>) -> Self {
        Self {
            unlisted: entries.clone(),
            entries,
            ..Self::default()
        }
    }

    /// Packs and the sources that some of them are read through.
    #[cfg(test)]
    pub(crate) fn of(
        packs: impl IntoIterator<Item = GitPackInventoryEntry>,
        mut sources: HashMap<MerkleHash, RemoteGitPackSource>,
    ) -> Arc<Self> {
        let mut inventory = Self::default();
        for pack in packs {
            inventory.add(pack, sources.remove(&pack.pack_id)).unwrap();
        }
        assert!(sources.is_empty(), "a source names no pack");
        Arc::new(inventory)
    }

    pub(crate) fn entries(&self) -> &HashMap<MerkleHash, GitPackInventoryEntry> {
        &self.entries
    }

    pub(crate) fn packs(&self) -> impl Iterator<Item = &GitPackInventoryEntry> {
        self.entries.values()
    }

    pub(crate) fn has_sources(&self) -> bool {
        !self.sources.is_empty()
    }

    pub(crate) fn source(&self, pack_id: &MerkleHash) -> Option<&Arc<RemoteGitPackSource>> {
        self.sources.get(pack_id)
    }

    pub(crate) fn preferred(&self) -> Option<&HashMap<MerkleHash, GitPackInventoryEntry>> {
        self.preferred.as_ref()
    }

    pub(crate) fn places_objects(&self) -> bool {
        !self.objects.layers.is_empty()
    }

    /// Packs without a complete object list. Only their indexes tell what they hold.
    pub(crate) fn unlisted(&self) -> &HashMap<MerkleHash, GitPackInventoryEntry> {
        &self.unlisted
    }

    /// Packs known to hold an object. One pack can appear more than once.
    pub(crate) fn placements<'a>(
        &'a self,
        oid: &'a [u8; 20],
    ) -> impl Iterator<Item = &'a GitPackInventoryEntry> {
        self.objects
            .packs_with(oid)
            .filter_map(|pack_id| self.entries.get(pack_id))
    }
}

fn state_error(reason: RepositoryStateError) -> Error {
    Error::RepositoryState { reason }
}

/// An object and the position of its pack in [`ObjectDirectory::packs`].
type Placement = ([u8; 20], u32);

/// Sorted layers of object placements. Copies share the layers.
#[derive(Clone, Default)]
struct ObjectDirectory {
    packs: Vec<MerkleHash>,
    /// Each layer is at least twice as long as the next one, so a lookup visits
    /// few of them and adding a pack rarely copies the long ones.
    layers: Vec<Arc<[Placement]>>,
}

impl ObjectDirectory {
    fn add(
        &mut self,
        known: &HashMap<MerkleHash, GitPackInventoryEntry>,
        objects: impl IntoIterator<Item = ([u8; 20], MerkleHash)>,
    ) -> Result<()> {
        let mut positions = HashMap::new();
        let mut rows = Vec::new();
        for (oid, pack_id) in objects {
            let position = match positions.entry(pack_id) {
                Entry::Occupied(position) => *position.get(),
                Entry::Vacant(position) => {
                    let next = u32::try_from(self.packs.len()).ok();
                    let Some(next) = next.filter(|_| known.contains_key(&pack_id)) else {
                        return Err(state_error(RepositoryStateError::InconsistentGeneration));
                    };
                    self.packs.push(pack_id);
                    *position.insert(next)
                }
            };
            rows.push((oid, position));
        }
        if rows.is_empty() {
            return Ok(());
        }
        let mut length = rows.len();
        let absorbed = self
            .layers
            .iter()
            .rev()
            .take_while(|layer| {
                let is_short = layer.len() < length.saturating_mul(2);
                length = length.saturating_add(layer.len());
                is_short
            })
            .count();
        for layer in self.layers.drain(self.layers.len() - absorbed..) {
            rows.extend_from_slice(&layer);
        }
        // The stable sort merges runs that are already in order.
        rows.sort();
        rows.dedup();
        self.layers.push(rows.into());
        Ok(())
    }

    fn packs_with<'a>(&'a self, oid: &'a [u8; 20]) -> impl Iterator<Item = &'a MerkleHash> {
        self.layers
            .iter()
            .flat_map(move |layer| {
                let start = layer.partition_point(|(held, _)| held < oid);
                let from = layer.get(start..).unwrap_or_default();
                from.iter().take_while(move |(held, _)| held == oid)
            })
            .filter_map(|(_, position)| self.packs.get(*position as usize))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn pack(number: u64) -> GitPackInventoryEntry {
        GitPackInventoryEntry {
            pack_id: MerkleHash::from([number, 0, 0, 0]),
            object_count: 1,
            pack_size: 100,
        }
    }

    fn oid(number: u64) -> [u8; 20] {
        let mut oid = [0; 20];
        // Spread the bytes so that neighboring numbers are not neighboring rows.
        oid[..8].copy_from_slice(&number.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
        oid
    }

    fn holders(inventory: &PackInventory, object: u64) -> BTreeSet<MerkleHash> {
        let oid = oid(object);
        inventory
            .placements(&oid)
            .map(|pack| pack.pack_id)
            .collect()
    }

    #[test]
    fn placements_name_every_pack_that_holds_an_object() {
        let mut inventory = PackInventory::default();
        let mut expected = BTreeMap::<u64, BTreeSet<MerkleHash>>::new();
        for number in 0..500 {
            let pack = pack(number);
            inventory.add(pack, None).unwrap();
            // Sizes vary, and every pack shares one object with its neighbor.
            let objects = (0..number % 7 + 1).map(|object| number * 5 + object);
            for object in objects.clone() {
                expected.entry(object).or_default().insert(pack.pack_id);
            }
            inventory
                .place(objects.map(|object| (oid(object), pack.pack_id)))
                .unwrap();
        }

        for object in 0..500 * 5 + 20 {
            let packs = expected.get(&object).cloned().unwrap_or_default();
            assert_eq!(holders(&inventory, object), packs, "object {object}");
        }
    }

    #[test]
    fn adding_packs_keeps_few_layers_and_shares_the_long_ones() {
        let mut inventory = PackInventory::default();
        let mut copied = 0;
        for number in 0..4_096 {
            let pack = pack(number);
            let mut next = inventory.clone();
            next.add(pack, None).unwrap();
            // Sizes that fall from one pack to the next never collide exactly.
            let count = 64 - number % 64;
            next.place((0..count).map(|object| (oid(number * 64 + object), pack.pack_id)))
                .unwrap();
            copied += next
                .objects
                .layers
                .iter()
                .filter(|layer| {
                    !inventory
                        .objects
                        .layers
                        .iter()
                        .any(|kept| Arc::ptr_eq(kept, layer))
                })
                .map(|layer| layer.len())
                .sum::<usize>();
            inventory = next;
        }

        let layers = inventory.objects.layers.iter().map(|layer| layer.len());
        let total = layers.clone().sum::<usize>();
        assert_eq!(total, 4_096 * 65 / 2);
        assert!(
            layers
                .clone()
                .zip(layers.skip(1))
                .all(|(long, short)| long >= 2 * short)
        );
        assert!(copied < 20 * total, "copied {copied} rows for {total}");
    }

    #[test]
    fn a_copy_does_not_change_the_inventory_it_came_from() {
        let mut before = PackInventory::default();
        before.add(pack(1), None).unwrap();
        before.place([(oid(1), pack(1).pack_id)]).unwrap();
        let mut after = before.clone();
        after.add(pack(2), None).unwrap();
        after.place([(oid(1), pack(2).pack_id)]).unwrap();

        assert_eq!(before.len(), 1);
        assert_eq!(holders(&before, 1), BTreeSet::from([pack(1).pack_id]));
        assert_eq!(holders(&after, 1).len(), 2);
    }

    #[test]
    fn only_a_complete_list_excludes_a_pack_from_other_lookups() {
        let mut inventory = PackInventory::default();
        for number in 1..=2 {
            inventory.add(pack(number), None).unwrap();
        }
        inventory.place([(oid(1), pack(1).pack_id)]).unwrap();
        assert_eq!(inventory.unlisted().len(), 2);

        let incomplete = inventory.list([(pack(2).pack_id, Vec::new())]);
        assert!(matches!(incomplete, Err(Error::RepositoryState { .. })));
        assert_eq!(inventory.unlisted().len(), 2);

        // The second source of a pack repeats its list.
        for _ in 0..2 {
            let list = (pack(2).pack_id, vec![oid(2)]);
            inventory.list([list.clone(), list]).unwrap();
            assert_eq!(holders(&inventory, 2), BTreeSet::from([pack(2).pack_id]));
            assert!(inventory.unlisted().keys().eq([&pack(1).pack_id]));
        }
    }

    #[test]
    fn an_inventory_refuses_packs_that_it_cannot_bind() {
        let mut inventory = PackInventory::default();
        inventory.add(pack(1), None).unwrap();
        let reason = |result: Result<()>| match result {
            Err(Error::RepositoryState { reason }) => reason,
            other => panic!("expected a state error, got {other:?}"),
        };

        assert_eq!(
            reason(inventory.add(pack(1), None)),
            RepositoryStateError::DuplicatePack
        );
        assert_eq!(
            reason(inventory.prefer([pack(2).pack_id])),
            RepositoryStateError::InconsistentGeneration
        );
        assert_eq!(
            reason(inventory.place([(oid(1), pack(2).pack_id)])),
            RepositoryStateError::InconsistentGeneration
        );
        let short = RemoteGitPackSource::inline(
            bytes::Bytes::from_static(b"short"),
            bytes::Bytes::from_static(b"index"),
            bytes::Bytes::from_static(b"reverse"),
            None,
        )
        .unwrap();
        assert_eq!(
            reason(inventory.bind(&pack(1).pack_id, short)),
            RepositoryStateError::InconsistentGeneration
        );
    }
}
