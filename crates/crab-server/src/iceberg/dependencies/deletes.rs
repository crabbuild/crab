//! Verify the transition from position deletes to vectors on each retained
//! parent edge. Snapshot order in the metadata array is not ancestry.

use std::{collections::BTreeMap, sync::Arc};

use crab_metadata::iceberg_avro::ParseResult;
use roaring::RoaringTreemap;

use super::{
    super::metadata::Snapshot,
    CatalogError, MAX_REFERENCES, invalid,
    lineage::{File, LIMIT, Verifier, bitmap_weight},
};

type Mask = Arc<RoaringTreemap>;

#[derive(Default, Debug)]
pub(super) struct Positions {
    files: BTreeMap<String, Mask>,
    records: u64,
}

impl Positions {
    pub(super) fn add(&mut self, target: &str, position: i64) -> ParseResult<()> {
        let position = u64::try_from(position)?;
        if target.is_empty() || target.len() > 2048 {
            return Err("Invalid Iceberg position delete path".into());
        }
        if let Some((last, offsets)) = self.files.last_key_value()
            && (target < last.as_str()
                || (target == last && offsets.max().is_some_and(|last| position < last)))
        {
            return Err("Unsorted Iceberg position deletes".into());
        }
        if !self.files.contains_key(target) {
            if self.files.len() >= MAX_REFERENCES {
                return Err("Too many position delete targets".into());
            }
            self.files.insert(target.to_owned(), Mask::default());
        }
        let mut last = self
            .files
            .last_entry()
            .ok_or("Missing position delete target")?;
        Arc::make_mut(last.get_mut()).insert(position);
        self.records += 1;
        if self.records.is_multiple_of(65536) && self.weight() > LIMIT {
            return Err("Iceberg position delete budget exceeded".into());
        }
        Ok(())
    }

    pub(super) fn weight(&self) -> u64 {
        self.files
            .iter()
            .map(|(path, mask)| path.len() as u64 + 96 + bitmap_weight(mask))
            .sum()
    }
}

struct Data {
    first: Option<u64>,
    deleted: Mask,
}

#[derive(Default)]
struct State {
    files: BTreeMap<String, Data>,
    weight: u64,
}

#[derive(Default)]
pub(super) struct History {
    children: BTreeMap<i64, usize>,
    parents: BTreeMap<i64, State>,
    weight: u64,
}

impl History {
    pub(super) fn new(snapshots: &[&Snapshot]) -> Result<Self, CatalogError> {
        let mut history = Self::default();
        let sequences: BTreeMap<_, _> = snapshots
            .iter()
            .map(|s| (s.snapshot_id, s.sequence_number))
            .collect();
        for snapshot in snapshots {
            if snapshot.first_row_id.is_some()
                && let Some(id) = snapshot.parent_snapshot_id
                && let Some(sequence) = sequences.get(&id)
            {
                if *sequence >= snapshot.sequence_number {
                    return Err(invalid(
                        &snapshot.manifest_list,
                        "Invalid Iceberg parent sequence",
                    ));
                }
                *history.children.entry(id).or_default() += 1;
            }
        }
        Ok(history)
    }

    pub(super) fn observe(
        &mut self,
        snapshot: &Snapshot,
        live: &BTreeMap<String, File<'_>>,
        verified: &Verifier,
        root: &str,
    ) -> Result<(), CatalogError> {
        let mut current = State::default();
        for (path, file) in live {
            if file.claim.content == 0 {
                current.files.insert(
                    path.clone(),
                    Data {
                        first: file.first,
                        deleted: verified.rows(path)?.deleted.clone(),
                    },
                );
            }
        }
        for (path, file) in live {
            if file.claim.content != 1 {
                continue;
            }
            for (target, positions) in &verified.rows(path)?.positions.files {
                super::validate_location(root, target)?;
                if file
                    .record
                    .target
                    .as_ref()
                    .is_some_and(|declared| declared != target)
                {
                    return Err(invalid(
                        path,
                        "Position delete contradicts referenced data file",
                    ));
                }
                // Multi-target files can outlive some data files. Only rows
                // in the applicable partition and sequence scope contribute.
                let Some(data) = live.get(target).filter(|data| data.claim.content == 0) else {
                    continue;
                };
                if file.record.sequence < data.record.sequence
                    || file.record.partition != data.record.partition
                {
                    continue;
                }
                if positions.max().is_some_and(|pos| pos >= data.claim.rows) {
                    return Err(invalid(path, "Position delete outside target file"));
                }
                let rows = current
                    .files
                    .get_mut(target)
                    .ok_or_else(|| invalid(target, "Missing position delete target"))?;
                // Engines ignore the legacy delete file when a DV is present.
                // Never repair an incomplete vector by unioning it here.
                if data.vector.is_some() {
                    covers(target, positions, &rows.deleted)?;
                } else if rows.deleted.is_empty() {
                    rows.deleted = positions.clone();
                } else {
                    *Arc::make_mut(&mut rows.deleted) |= positions.as_ref();
                }
            }
        }

        self.compare(snapshot, current)
    }

    fn compare(&mut self, snapshot: &Snapshot, mut current: State) -> Result<(), CatalogError> {
        if snapshot.first_row_id.is_some()
            && let Some(id) = snapshot.parent_snapshot_id
            && let Some(remaining) = self.children.get_mut(&id)
        {
            let parent = self
                .parents
                .get(&id)
                .ok_or_else(|| invalid(&snapshot.manifest_list, "Unverified Iceberg parent"))?;
            for (path, old) in &parent.files {
                // Rewrites can remove a data file entirely. A retained
                // immutable file must not resurrect a deleted position.
                if let Some(new) = current.files.get(path) {
                    if old.first.is_some() && old.first != new.first {
                        return Err(invalid(path, "Retained data file changed its first row ID"));
                    }
                    covers(path, &old.deleted, &new.deleted)?;
                }
            }
            *remaining -= 1;
            if *remaining == 0 {
                self.weight -= parent.weight;
                self.parents.remove(&id);
            }
        }
        if self.children.contains_key(&snapshot.snapshot_id) {
            current.weight = current
                .files
                .iter()
                .map(|(path, data)| path.len() as u64 + 96 + bitmap_weight(&data.deleted))
                .sum();
            self.weight += current.weight;
            if self.weight > LIMIT {
                return Err(invalid(
                    &snapshot.manifest_list,
                    "Iceberg parent evidence budget exceeded",
                ));
            }
            self.parents.insert(snapshot.snapshot_id, current);
        }
        Ok(())
    }
}

fn covers(target: &str, required: &Mask, actual: &Mask) -> Result<(), CatalogError> {
    if !Arc::ptr_eq(required, actual) && !required.is_subset(actual) {
        return Err(invalid(
            target,
            "Iceberg snapshot would restore deleted positions",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: i64, parent: Option<i64>) -> Snapshot {
        serde_json::from_value(serde_json::json!({
            "snapshot-id":id,"sequence-number":id,"parent-snapshot-id":parent,
            "manifest-list":"list","timestamp-ms":1,"summary":{"operation":"delete"},
            "first-row-id":0,"added-rows":0
        }))
        .unwrap()
    }

    fn state(first: u64, positions: &[u64]) -> State {
        let data = Data {
            first: Some(first),
            deleted: Arc::new(positions.iter().copied().collect()),
        };
        State {
            files: BTreeMap::from([("data".to_owned(), data)]),
            weight: 0,
        }
    }

    #[test]
    fn sibling_snapshots_use_their_shared_parent_until_both_are_checked() {
        let root = snapshot(1, None);
        let a = snapshot(2, Some(1));
        let b = snapshot(3, Some(1));
        let mut history = History::new(&[&b, &root, &a]).unwrap();
        history.compare(&root, state(3, &[2])).unwrap();
        history.compare(&a, state(3, &[1, 2])).unwrap();
        history.compare(&b, state(3, &[2, 3])).unwrap();
        assert!(history.parents.is_empty());
        assert_eq!(history.weight, 0);
    }

    #[test]
    fn retained_files_cannot_be_reassigned_and_expired_parents_are_not_siblings() {
        let root = snapshot(1, None);
        let child = snapshot(3, Some(1));
        let mut history = History::new(&[&root, &child]).unwrap();
        history.compare(&root, state(10, &[])).unwrap();
        assert!(history.compare(&child, state(11, &[])).is_err());
        assert!(History::new(&[&root, &snapshot(3, Some(3))]).is_err());
        let mut expired = History::new(&[&child]).unwrap();
        expired.compare(&child, state(11, &[])).unwrap();
    }

    #[tokio::test]
    async fn avro_position_deletes_project_field_ids_and_ignore_deleted_row_payloads() {
        use super::super::{lineage::Rows, physical};
        use apache_avro::{Schema, Writer, types::Value};
        use crab_storage::Store;
        use object_store::{memory::InMemory, path::Path};
        let schema = Schema::parse_str(
            r#"{"type":"record","name":"entry","fields":[
            {"name":"offset","type":"long","field-id":2147483545},
            {"name":"target","type":"string","field-id":2147483546},
            {"name":"row","field-id":2147483544,"type":{"type":"record","name":"data","fields":[]}}
        ]}"#,
        )
        .unwrap();
        let mut writer = Writer::new(&schema, Vec::new());
        for (name, pos) in [("a", 1), ("a", 9), ("b", 0)] {
            writer
                .append(Value::Record(vec![
                    ("offset".into(), Value::Long(pos)),
                    ("target".into(), Value::String(name.into())),
                    ("row".into(), Value::Record(Vec::new())),
                ]))
                .unwrap();
        }
        let bytes = writer.into_inner().unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        let path = Path::from("positions.avro");
        let claim = physical::Claim {
            format: physical::Format::Avro,
            rows: 3,
            size: bytes.len() as u64,
            file_sequence: 1,
            content: 1,
        };
        store.put(&path, bytes.into()).await.unwrap();
        let rows = physical::verify(&store, &path, path.as_ref(), claim, 0, Rows::default())
            .await
            .unwrap();
        assert_eq!(rows.positions.files["a"].iter().collect::<Vec<_>>(), [1, 9]);
        assert_eq!(rows.positions.files["b"].iter().collect::<Vec<_>>(), [0]);
    }

    #[test]
    fn positions_require_sorted_targets_and_nonnegative_offsets() {
        let mut positions = Positions::default();
        positions.add("a", 10).unwrap();
        positions.add("b", 2).unwrap();
        assert!(positions.add("a", 11).is_err());
        assert!(positions.add("b", 1).is_err());
        assert!(positions.add("c", -1).is_err());
    }
}
