//! Verify the transition from position deletes to vectors on each retained
//! parent edge. Snapshot order in the metadata array is not ancestry.

mod rewrite;

use std::{collections::BTreeMap, sync::Arc};

use crab_metadata::iceberg_avro::ParseResult;
use roaring::RoaringTreemap;

use super::{
    super::metadata::Snapshot,
    CatalogError, MAX_REFERENCES, invalid,
    lineage::{File, LIMIT, Rows, Verifier, bitmap_weight},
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

#[derive(Clone)]
struct Data {
    rows: Arc<Rows>,
    count: u64,
    first: Option<u64>,
    sequence: u64,
    deleted: Mask,
}

#[derive(Default)]
pub(super) struct State {
    lineage: bool,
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

    pub(super) async fn observe(
        &mut self,
        snapshot: &Snapshot,
        live: &BTreeMap<String, File<'_>>,
        verified: &Verifier<'_>,
        root: &str,
        store: &crab_storage::Store,
    ) -> Result<(), CatalogError> {
        let current = State::new(snapshot, live, verified, root)?;
        // A parentless snapshot starts from an empty table. A named,
        // expired parent instead has unknown contents.
        let empty = State::default();
        let parent = match snapshot.parent_snapshot_id {
            Some(id) => self.parents.get(&id),
            None => Some(&empty),
        };
        if current.lineage
            && snapshot.operation() == "replace"
            && let Some(parent) = parent
        {
            let before = parent.changed(&current);
            let after = current.changed(parent);
            let compare_ids = parent.lineage;
            let old = before.iter().map(|(_, file)| (*file).clone()).collect();
            let new = after.iter().map(|(_, file)| (*file).clone()).collect();
            tokio::task::spawn_blocking(move || verify_rewrite(old, new, compare_ids))
                .await
                .map_err(|_| {
                    CatalogError::Internal("Iceberg rewrite verification failed".into())
                })??;
            rewrite::verify(store, verified, before, after, compare_ids, snapshot).await?;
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
                    // An equality predicate can be materialized into a DV.
                    // The converse would violate the position delete rule.
                    if !old.rows.matches.is_empty()
                        && !Arc::ptr_eq(&old.rows.matches, &new.rows.matches)
                        && !old.rows.matches.is_subset(&new.rows.matches)
                    {
                        let remaining = old.rows.matches.as_ref() - new.rows.matches.as_ref();
                        covers(path, &remaining, &new.deleted)?;
                    }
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
                .map(|(path, data)| {
                    path.len() as u64 + 96 + bitmap_weight(&data.deleted) + data.rows.weight()
                        - bitmap_weight(&data.rows.deleted)
                })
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

impl State {
    pub(super) fn new(
        snapshot: &Snapshot,
        live: &BTreeMap<String, File<'_>>,
        verified: &Verifier<'_>,
        root: &str,
    ) -> Result<Self, CatalogError> {
        let mut current = State {
            lineage: snapshot.first_row_id.is_some(),
            ..Default::default()
        };
        for (path, file) in live {
            if file.claim.content == 0 {
                current.files.insert(
                    path.clone(),
                    Data {
                        first: file.first,
                        sequence: file.record.sequence as u64,
                        count: file.claim.rows,
                        rows: verified.rows(path)?.clone(),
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

        Ok(current)
    }

    #[cfg(feature = "iceberg-query")]
    pub(super) fn masks(self) -> impl Iterator<Item = (String, RoaringTreemap)> {
        self.files
            .into_iter()
            .map(|(path, file)| (path, file.deleted.as_ref() | file.rows.matches.as_ref()))
    }

    pub(super) fn preview(self) -> Result<Vec<super::PreviewFile>, CatalogError> {
        self.files
            .into_values()
            .map(|file| {
                let bytes =
                    file.rows.source.clone().ok_or_else(|| {
                        CatalogError::Internal("Missing browser data file".into())
                    })?;
                let deleted = file.deleted.as_ref() | file.rows.matches.as_ref();
                Ok(super::PreviewFile { bytes, deleted })
            })
            .collect()
    }

    fn changed(&self, other: &State) -> Vec<(&str, &Data)> {
        self.files
            .iter()
            .filter(|(path, data)| {
                !other.files.get(*path).is_some_and(|peer| {
                    (peer.first == data.first || !self.lineage || !other.lineage)
                        && Arc::ptr_eq(&data.rows, &peer.rows)
                        && Arc::ptr_eq(&data.deleted, &peer.deleted)
                })
            })
            .map(|(path, data)| (path.as_str(), data))
            .collect()
    }
}

#[derive(Default)]
pub(super) struct Delta {
    pub(super) points: Vec<u64>,
    pub(super) flips: RoaringTreemap,
}

fn verify_rewrite(
    before: Vec<Data>,
    after: Vec<Data>,
    compare_ids: bool,
) -> Result<(), CatalogError> {
    if !compare_ids {
        // The v2 parent has no assigned IDs. Its live count still has to
        // survive a metadata-only rewrite or compaction during the upgrade.
        let count = |files: &[Data]| {
            files
                .iter()
                .map(|file| {
                    u128::from(
                        file.count - (file.deleted.as_ref() | file.rows.matches.as_ref()).len(),
                    )
                })
                .sum::<u128>()
        };
        if count(&before) != count(&after) {
            return Err(CatalogError::BadRequest(
                "Iceberg rewrite changed the live row count".into(),
            ));
        }
        return Ok(());
    }

    let mut changes = BTreeMap::new();
    for file in before.into_iter().chain(after) {
        if let Some(first) = file.first {
            file.rows.changes(
                first,
                file.count,
                &file.deleted,
                file.sequence,
                &mut changes,
            )?;
        }
    }
    // ID uniqueness per snapshot makes equality of these per-sequence
    // sets equivalent to preserving every live (ID, last update) pair.
    for Delta { mut points, flips } in changes.into_values() {
        // Sorting the paired endpoints produces the symmetric difference of
        // the two sets of inherited ranges. It must match the bitmap exactly,
        // including the absence of any extra explicit ID outside those ranges.
        points.sort_unstable();
        let mut covered = 0;
        for &[start, end] in points.as_chunks::<2>().0 {
            let n = end - start;
            if flips.range_cardinality(start..end) != n {
                return Err(CatalogError::BadRequest(
                    "Iceberg rewrite changed live row IDs or their update sequences".into(),
                ));
            }
            covered += n;
        }
        if covered != flips.len() {
            return Err(CatalogError::BadRequest(
                "Iceberg rewrite changed live row IDs or their update sequences".into(),
            ));
        }
    }
    Ok(())
}

fn covers(
    target: &str,
    required: &RoaringTreemap,
    actual: &RoaringTreemap,
) -> Result<(), CatalogError> {
    if !std::ptr::eq(required, actual) && !required.is_subset(actual) {
        return Err(invalid(
            target,
            "Iceberg snapshot would restore deleted positions",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
