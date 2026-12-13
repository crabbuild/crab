//! Per-input scan of a retained snapshot. Only Crab opens storage objects.
use std::{
    collections::BTreeSet,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::{Store, StoreLayout};
use parquet::{
    basic::ConvertedType,
    file::{
        metadata::{ColumnChunkMetaData, ParquetMetaDataReader},
        statistics::Statistics,
    },
};
use roaring::RoaringTreemap;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{
    super::{
        metadata::Snapshot,
        preview::{MAX_ROWS, unsupported},
        scan_plan::{Comparison, ScanPlan},
    },
    CatalogError, Partition, PartitionValue, PreviewFile, TableMetadata, check_snapshot, deletes,
    key, lineage, physical, scan_manifests, tree,
};

const MAX_READ: u64 = 32 << 20;
const MAX_REQUESTS: u64 = 2048;
const MAX_ENTRIES: usize = 1024;

#[derive(Default)]
pub(super) struct Budget {
    bytes: AtomicU64,
    requests: AtomicU64,
}

impl Budget {
    pub(super) fn charge(&self, len: u64) -> Result<(), CatalogError> {
        if self.requests.fetch_add(1, Ordering::Relaxed) >= MAX_REQUESTS
            || len > MAX_READ
            || self.bytes.fetch_add(len, Ordering::Relaxed) > MAX_READ - len
        {
            return Err(unsupported("Query exceeds the data and delete read budget"));
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
pub(in crate::iceberg) struct Metrics {
    files: usize,
    selected_files: usize,
    groups: usize,
    selected_groups: usize,
    selected_rows: u64,
    read_bytes: u64,
    reads: u64,
}

struct Filter {
    id: i32,
    op: Comparison,
    value: i64,
}

impl Filter {
    fn possible(&self, min: i64, max: i64) -> bool {
        if min > max {
            return true;
        }
        let v = self.value;
        match self.op {
            Comparison::Eq => (min..=max).contains(&v),
            Comparison::Ne => min != v || max != v,
            Comparison::Lt => min < v,
            Comparison::Le => min <= v,
            Comparison::Gt => max > v,
            Comparison::Ge => max >= v,
        }
    }

    fn partition(&self, specs: &[Value], partition: &Partition) -> bool {
        let Some(fields) = specs
            .iter()
            .find(|s| s["spec-id"] == partition.spec_id)
            .and_then(|spec| spec["fields"].as_array())
        else {
            return true;
        };
        fields.iter().all(|field| {
            if field["source-id"] != self.id || field["transform"] != "identity" {
                return true;
            }
            let Some(id) = field["field-id"]
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
            else {
                return true;
            };
            let v = match partition.values.get(&id) {
                Some(PartitionValue::Int(v)) => i64::from(*v),
                Some(PartitionValue::Long(v)) => *v,
                Some(PartitionValue::Null) => return false,
                _ => return true,
            };
            self.possible(v, v)
        })
    }
}

fn bounds(column: &ColumnChunkMetaData) -> Option<(i64, i64)> {
    // Do not interpret temporal, decimal or unsigned physical integers as signed SQL values.
    let desc = column.column_descr();
    if desc.logical_type_ref().is_some() || desc.converted_type() != ConvertedType::NONE {
        return None;
    }
    let stats = column.statistics()?;
    if !stats.min_is_exact() || !stats.max_is_exact() {
        return None;
    }
    match stats {
        Statistics::Int32(s) => Some((i64::from(*s.min_opt()?), i64::from(*s.max_opt()?))),
        Statistics::Int64(s) => Some((*s.min_opt()?, *s.max_opt()?)),
        _ => None,
    }
}

#[derive(Default)]
struct Projection {
    ids: BTreeSet<i32>,
    filters: Vec<Filter>,
}

impl Projection {
    fn new(schema: &Value, plan: &ScanPlan) -> Result<Self, CatalogError> {
        let invalid = || unsupported("Invalid query field");
        let mut projection = Self::default();
        for field in schema["fields"].as_array().ok_or_else(invalid)? {
            let id = field["id"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(invalid)?;
            projection.ids.insert(id);
            if matches!(field["type"].as_str(), Some("int" | "long")) {
                for (name, op, value) in &plan.filters {
                    if field["name"] == name.as_str() {
                        projection.filters.push(Filter {
                            id,
                            op: *op,
                            value: *value,
                        });
                    }
                }
            }
        }
        Ok(projection)
    }
}

struct Group {
    index: u32,
    rows: Range<u64>,
    columns: Vec<Range<u64>>,
    expanded: u64,
}

struct FilePlan {
    groups: Vec<Group>,
    total: usize,
}

fn inspect(
    footer: &[u8],
    offset: u64,
    rows: u64,
    projection: &Projection,
) -> ParseResult<FilePlan> {
    let metadata = ParquetMetaDataReader::decode_metadata(footer)?;
    if u64::try_from(metadata.file_metadata().num_rows())? != rows {
        return Err("Parquet record count differs from manifest".into());
    }
    let mut start = 0u64;
    let mut groups = Vec::new();
    for (index, group) in metadata.row_groups().iter().enumerate() {
        let end = start
            .checked_add(u64::try_from(group.num_rows())?)
            .ok_or("Row count overflow")?;
        let mut ids = BTreeSet::new();
        let mut columns = Vec::new();
        let mut expanded = 0u64;
        let mut keep = true;
        for column in group.columns() {
            let range = physical::column_range(column, offset, group.num_rows())?;
            let desc = column.column_descr();
            let info = desc.self_type().get_basic_info();
            if desc.path().parts().len() != 1
                || desc.max_rep_level() != 0
                || !info.has_id()
                || !ids.insert(info.id())
            {
                return Err("Expected distinct flat Parquet field IDs".into());
            }
            if !projection.ids.contains(&info.id()) {
                continue;
            }
            if let Some((min, max)) = bounds(column) {
                keep &= projection
                    .filters
                    .iter()
                    .filter(|f| f.id == info.id())
                    .all(|f| f.possible(min, max));
            }
            expanded = expanded
                .checked_add(u64::try_from(column.uncompressed_size())?)
                .ok_or("Column size overflow")?;
            columns.push(range);
        }
        if keep && start != end {
            groups.push(Group {
                index: u32::try_from(index)?,
                rows: start..end,
                columns,
                expanded,
            });
        }
        start = end;
    }
    if start != rows {
        return Err("Incomplete row group coverage".into());
    }
    Ok(FilePlan {
        groups,
        total: metadata.num_row_groups(),
    })
}

pub(in crate::iceberg) async fn files(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    snapshot: &Snapshot,
    schema: &Value,
    plan: &ScanPlan,
    metrics: &mut Metrics,
) -> Result<Vec<PreviewFile>, CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    let projection = Arc::new(Projection::new(schema, plan)?);
    let (paths, index) =
        scan_manifests(repository, layout, &root, metadata, snapshot, MAX_ENTRIES).await?;
    let upper = metadata.next_row_id.unwrap_or(i64::MAX);
    let mut live = check_snapshot(snapshot, &paths, &index, upper)?;
    // Check ownership before removing even an impossible candidate. Delete
    // files stay in scope until the shared sequence and partition checks run.
    for manifest in index.values() {
        for path in manifest.references.files.keys() {
            key(repository, layout, &root, path)?;
        }
    }
    metrics.files = live.values().filter(|f| f.claim.content == 0).count();
    live.retain(|_, file| {
        file.claim.content != 0
            || projection
                .filters
                .iter()
                .all(|f| f.partition(&metadata.partition_specs, &file.record.partition))
    });
    let mut deletes = 0u64;
    for file in live.values() {
        if file.claim.content != 0 {
            deletes = deletes.saturating_add(file.claim.rows)
        }
        if let Some(vector) = &file.vector {
            deletes = deletes.saturating_add(vector.cardinality)
        }
    }
    if deletes > u64::from(MAX_ROWS) {
        return Err(unsupported("Query exceeds the delete row budget"));
    }
    let budget = Arc::new(Budget::default());
    let mut verified = lineage::Verifier::new(
        &metadata.schemas,
        &metadata.partition_specs,
        Default::default(),
    );
    verified.scan = Some(budget.clone());
    verified
        .check(repository, layout, &root, &live, upper)
        .await?;
    let masks = deletes::State::new(snapshot, &live, &verified, &root)?.masks();
    let store = layout.store();
    let mut files = Vec::new();
    let mut expanded = 0u64;
    let mut payload = 0usize;
    for (path, deleted) in masks {
        let (source, claim, _) = verified.data_source(&path)?;
        let (footer, offset, tail) = physical::footer(store, &source, &path, None).await?;
        let bytes = footer.clone();
        let fields = projection.clone();
        let selected =
            physical::decode(&path, move || inspect(&bytes, offset, claim.rows, &fields)).await?;
        metrics.groups += selected.total;
        metrics.selected_groups += selected.groups.len();
        if selected.groups.is_empty() {
            continue;
        }
        metrics.selected_files += 1;
        let mut bytes = claim.size.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(footer.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&footer);
        bytes.extend_from_slice(&(selected.groups.len() as u32).to_le_bytes());
        for group in &selected.groups {
            bytes.extend_from_slice(&group.index.to_le_bytes())
        }
        let mut mask = RoaringTreemap::new();
        let mut positions = deleted.iter().peekable();
        let mut base = 0;
        for group in selected.groups {
            let count = group.rows.end - group.rows.start;
            metrics.selected_rows = metrics.selected_rows.saturating_add(count);
            expanded = expanded.saturating_add(group.expanded);
            if metrics.selected_rows > u64::from(MAX_ROWS) || expanded > 64 << 20 {
                return Err(unsupported(
                    "Query exceeds the selected row or expanded column budget",
                ));
            }
            // File-absolute delete ordinals must survive skipped row groups.
            while let Some(pos) = positions.next_if(|p| *p < group.rows.end) {
                if pos >= group.rows.start {
                    mask.insert(base + (pos - group.rows.start));
                }
            }
            base += count;
            for range in group.columns {
                let start = range.start;
                let tail_start = source.size - tail.len() as u64;
                let chunk = if start >= tail_start {
                    tail.slice((start - tail_start) as usize..(range.end - tail_start) as usize)
                } else {
                    source.read(store, &path, range).await?
                };
                if payload + bytes.len() + chunk.len() + 12 > MAX_READ as usize {
                    return Err(unsupported("Query exceeds worker input budget"));
                }
                bytes.extend_from_slice(&start.to_le_bytes());
                bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
                bytes.extend_from_slice(&chunk);
            }
        }
        payload += bytes.len() + 8 + 4 * mask.len() as usize;
        if payload > MAX_READ as usize {
            return Err(unsupported("Query exceeds worker input budget"));
        }
        files.push(PreviewFile {
            bytes: Bytes::from(bytes),
            deleted: mask,
        });
    }
    metrics.read_bytes = budget.bytes.load(Ordering::Relaxed);
    metrics.reads = budget.requests.load(Ordering::Relaxed);
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identity_pruning_binds_spec_and_source_ids_and_retains_unknowns() {
        let specs = [
            json!({"spec-id":1,"fields":[{"source-id":3,"field-id":1000,"transform":"identity"}]}),
            json!({"spec-id":2,"fields":[{"source-id":3,"field-id":1000,"transform":"bucket[8]"}]}),
        ];
        let filter = Filter {
            id: 3,
            op: Comparison::Eq,
            value: 17,
        };
        for (spec_id, value, keep) in [
            (1, PartitionValue::Int(16), false),
            (1, PartitionValue::Long(17), true),
            (1, PartitionValue::Null, false),
            (2, PartitionValue::Int(1), true),
            (0, PartitionValue::Long(0), true),
        ] {
            let partition = Partition {
                spec_id,
                values: [(1000, value)].into(),
            };
            assert_eq!(filter.partition(&specs, &partition), keep);
        }
    }

    #[test]
    fn comparisons_keep_boundary_values_and_unknown_bounds() {
        for (op, below, equal, above) in [
            (Comparison::Eq, false, true, false),
            (Comparison::Ne, true, false, true),
            (Comparison::Lt, true, false, false),
            (Comparison::Le, true, true, false),
            (Comparison::Gt, false, false, true),
            (Comparison::Ge, false, true, true),
        ] {
            let filter = Filter {
                id: 1,
                op,
                value: 0,
            };
            assert_eq!(filter.possible(i64::MIN, -1), below);
            assert_eq!(filter.possible(0, 0), equal);
            assert_eq!(filter.possible(1, i64::MAX), above);
            assert!(filter.possible(-1, 1));
            assert!(filter.possible(1, -1));
        }
    }
}
