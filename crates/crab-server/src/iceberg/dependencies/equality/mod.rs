//! Resolve equality deletes by Iceberg field ID, independent of file order
//! and column names. A tuple only deletes rows with an older data sequence.

mod projection;
mod types;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use apache_avro::types::Value;
use crab_metadata::iceberg_avro::ParseResult;
use serde_json::Value as Json;

use super::{
    CatalogError, DataFile, invalid,
    lineage::{File, LIMIT, Rows, Verifier},
};
use types::{Cell, Column};

pub(super) fn ids(content: i32, value: Option<&Value>) -> ParseResult<Vec<i32>> {
    match (content, value) {
        (2, Some(Value::Array(values))) if !values.is_empty() => {
            let mut ids = values
                .iter()
                .map(|v| match v {
                    Value::Int(id) if (0..=i32::MAX - 200).contains(id) => Ok(*id),
                    _ => Err("Invalid Iceberg equality field ID"),
                })
                .collect::<Result<Vec<_>, _>>()?;
            ids.sort_unstable();
            if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err("Duplicate Iceberg equality field ID".into());
            }
            Ok(ids)
        }
        (2, _) => Err("Missing Iceberg equality field IDs".into()),
        (_, None) => Ok(Vec::new()),
        _ => Err("Only equality deletes can declare equality field IDs".into()),
    }
}

#[derive(Default, Debug)]
pub(super) struct Keys {
    values: BTreeSet<Arc<[Cell]>>,
    digest: Option<Box<blake3::Hasher>>,
    pub(super) weight: u64,
}

// Merge duplicate predicates by keeping the newest delete sequence. The
// same equality key can occur in many files or batches.
#[derive(Default)]
struct Group {
    keys: BTreeMap<Arc<[Cell]>, i64>,
    latest: i64,
}

#[derive(Default)]
struct Scope {
    groups: BTreeMap<Vec<i32>, Arc<Group>>,
    digest: blake3::Hasher,
    latest: i64,
}

#[derive(Default)]
pub(super) struct Index {
    global: Arc<Scope>,
    partitions: BTreeMap<Vec<u8>, Arc<Scope>>,
}

fn partition(record: &DataFile) -> Result<Vec<u8>, CatalogError> {
    serde_json::to_vec(&record.partition)
        .map_err(|_| CatalogError::BadRequest("Invalid equality delete partition".into()))
}

impl Index {
    pub(super) fn new(
        live: &BTreeMap<String, File<'_>>,
        verified: &Verifier<'_>,
    ) -> Result<Self, CatalogError> {
        let mut index = Self::default();
        for (path, file) in live {
            if file.claim.content != 2 {
                continue;
            }
            let record = file.record;
            let scope = if record.partition.values.is_empty() {
                &mut index.global
            } else {
                index.partitions.entry(partition(record)?).or_default()
            };
            let scope = Arc::get_mut(scope)
                .ok_or_else(|| CatalogError::Internal("Equality scope in use".into()))?;
            scope
                .digest
                .update(&(path.len() as u64).to_le_bytes())
                .update(path.as_bytes())
                .update(&record.sequence.to_le_bytes())
                .update(&(record.equality_ids.len() as u64).to_le_bytes());
            for id in &record.equality_ids {
                scope.digest.update(&id.to_le_bytes());
            }
            let keys = &verified.rows(path)?.keys;
            let digest = keys
                .digest
                .as_ref()
                .ok_or_else(|| invalid(path, "Missing verified equality keys"))?;
            scope.digest.update(digest.finalize().as_bytes());
            scope.latest = scope.latest.max(record.sequence);
            let group = scope.groups.entry(record.equality_ids.clone()).or_default();
            let group = Arc::get_mut(group)
                .ok_or_else(|| CatalogError::Internal("Equality group in use".into()))?;
            group.latest = group.latest.max(record.sequence);
            for key in &keys.values {
                let seq = group.keys.entry(key.clone()).or_default();
                *seq = (*seq).max(record.sequence);
            }
        }
        Ok(index)
    }

    pub(super) fn filter(&self, file: &File<'_>) -> Result<Filter, CatalogError> {
        let mut scopes = Vec::new();
        let sequence = file.record.sequence;
        if file.claim.content == 0 {
            if self.global.latest > sequence {
                scopes.push(self.global.clone());
            }
            if !self.partitions.is_empty()
                && let Some(local) = self.partitions.get(&partition(file.record)?)
                && local.latest > sequence
            {
                scopes.push(local.clone());
            }
        }
        Ok(Filter { scopes, sequence })
    }
}

pub(super) struct Filter {
    scopes: Vec<Arc<Scope>>,
    sequence: i64,
}

impl Filter {
    // Path declarations are immutable during a validation. Only reuse a
    // data projection with the same predicate sources and data sequence.
    pub(super) fn signature(&self) -> Option<blake3::Hash> {
        if self.scopes.is_empty() {
            return None;
        }
        let mut hash = blake3::Hasher::new();
        hash.update(&self.sequence.to_le_bytes());
        for scope in &self.scopes {
            hash.update(scope.digest.finalize().as_bytes());
        }
        Some(hash.finalize())
    }

    pub(super) fn plan(
        &self,
        schemas: &[Json],
        specs: &[Json],
        file: &DataFile,
        path: &str,
    ) -> Result<Arc<Plan>, CatalogError> {
        let ids = &file.equality_ids;
        let groups: Vec<_> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.groups.iter())
            .filter(|(_, group)| group.latest > self.sequence)
            .collect();
        let needed: BTreeSet<_> = ids
            .iter()
            .chain(groups.iter().flat_map(|(ids, _)| ids.iter()))
            .copied()
            .collect();
        let mut columns = needed
            .iter()
            .map(|id| Column::resolve(*id, schemas))
            .collect::<ParseResult<Vec<_>>>()
            .map_err(|e| invalid(path, &format!("Invalid Iceberg equality projection: {e}")))?;
        if !columns.is_empty() && ids.is_empty() {
            for column in &mut columns {
                column
                    .bind_identity(specs, &file.partition)
                    .map_err(|e| invalid(path, &format!("Invalid identity partition: {e}")))?;
            }
        }
        let positions: BTreeMap<_, _> = needed
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        let probes = groups
            .into_iter()
            .map(|(ids, group)| {
                let indices = ids.iter().map(|id| positions[id]).collect();
                (indices, group.clone())
            })
            .collect();
        Ok(Arc::new(Plan {
            columns,
            probes,
            sequence: self.sequence,
            collecting: !ids.is_empty(),
        }))
    }
}

#[derive(Default)]
pub(super) struct Plan {
    columns: Vec<Column>,
    probes: Vec<(Vec<usize>, Arc<Group>)>,
    sequence: i64,
    collecting: bool,
}

impl Plan {
    pub(super) fn active(&self) -> bool {
        !self.columns.is_empty()
    }

    pub(super) fn wants(&self, id: i32) -> bool {
        self.columns
            .binary_search_by_key(&id, |field| field.id)
            .is_ok()
    }

    fn accept(&self, position: u64, tuple: &[Cell], rows: &mut Rows) -> ParseResult<()> {
        if self
            .columns
            .iter()
            .zip(tuple)
            .any(|(field, value)| field.conflicts(value))
        {
            return Err("Equality field disagrees with its identity partition".into());
        }
        if self.collecting {
            if !rows.keys.values.contains(tuple) {
                rows.keys.weight += 96 + tuple.iter().map(Cell::weight).sum::<u64>();
                if rows.keys.weight > LIMIT {
                    return Err("Iceberg equality key budget exceeded".into());
                }
                // A restore can replace a delete file under the same path.
                // Bind cached matches to the typed tuples actually decoded.
                let hash = rows.keys.digest.get_or_insert_with(Default::default);
                for value in tuple {
                    match value {
                        Cell::Null => hash.update(&[0]),
                        Cell::Boolean(v) => hash.update(&[1, u8::from(*v)]),
                        Cell::Number(n) => hash.update(&[2]).update(&n.to_le_bytes()),
                        Cell::Binary(b) => hash
                            .update(&[3])
                            .update(&(b.len() as u64).to_le_bytes())
                            .update(b),
                    };
                }
                rows.keys.values.insert(Arc::from(tuple));
            }
        } else {
            let matched = self.probes.iter().any(|(indices, group)| {
                if indices.len() == tuple.len() {
                    group
                        .keys
                        .get(tuple)
                        .is_some_and(|seq| *seq > self.sequence)
                } else {
                    let key: Vec<_> = indices.iter().map(|&i| tuple[i].clone()).collect();
                    group
                        .keys
                        .get(key.as_slice())
                        .is_some_and(|seq| *seq > self.sequence)
                }
            });
            if matched {
                Arc::make_mut(&mut rows.matches).insert(position);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
