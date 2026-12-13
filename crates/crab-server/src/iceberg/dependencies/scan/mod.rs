//! Per-input scan of a retained snapshot. Only Crab opens storage objects.
mod predicates;
use predicates::Filter;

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
use parquet::file::metadata::ParquetMetaDataReader;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{
    super::{
        metadata::Snapshot,
        preview::{MAX_ROWS, unsupported},
        scan_plan::{MAX_SCAN_ROWS, MAX_TRANSFER, ScanPlan},
    },
    CatalogError, TableMetadata, check_snapshot, deletes, key, lineage, physical, scan_manifests,
    source::Source,
    tree,
};

const MAX_READ: u64 = MAX_TRANSFER as u64;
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
    manifests: usize,
    selected_manifests: usize,
    manifest_bytes: u64,
    files: usize,
    selected_files: usize,
    groups: usize,
    selected_groups: usize,
    selected_rows: u64,
    peak_group_bytes: usize,
    read_bytes: u64,
    reads: u64,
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
            for (name, test) in &plan.filters {
                if field["name"] == name.as_str()
                    && let Some(filter) = Filter::bind(id, &field["type"], test)
                {
                    projection.filters.push(filter);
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
            keep &= projection
                .filters
                .iter()
                .all(|f| f.column(info.id(), column));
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

struct File {
    path: String,
    source: Arc<Source>,
    rows: u64,
    deleted: Vec<u64>,
}

struct Open {
    groups: std::vec::IntoIter<Group>,
    footer: Bytes,
    tail: Bytes,
}

#[derive(Default)]
struct Cursor {
    index: usize,
    open: Option<Open>,
    rows: u64,
    expanded: u64,
}

#[derive(Default)]
pub(in crate::iceberg) struct Scan {
    files: Vec<File>,
    projection: Arc<Projection>,
    budget: Arc<Budget>,
    max_rows: u64,
    cursors: [Cursor; 2],
    transferred: usize,
    metrics: Metrics,
}

pub(in crate::iceberg) async fn plan_scan(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    snapshot: &Snapshot,
    schema: &Value,
    plan: &ScanPlan,
) -> Result<Scan, CatalogError> {
    let mut metrics = Metrics::default();
    let root = tree::table_location(repository, metadata.table_uuid);
    let projection = Arc::new(Projection::new(schema, plan)?);
    let (paths, index) = scan_manifests(
        repository,
        layout,
        &root,
        metadata,
        snapshot,
        MAX_ENTRIES,
        |list, size| {
            metrics.manifests = list.manifests.len();
            // A deletion vector must resolve its target in check_snapshot.
            // Keep the complete graph until that proof is available independently.
            if list.manifests.values().all(|m| m.content == 0) {
                list.manifests.retain(|path, m| {
                    list.summaries.get(path).is_none_or(|fields| {
                        projection
                            .filters
                            .iter()
                            .all(|f| f.manifest(&metadata.partition_specs, m.spec_id, fields))
                    })
                });
            }
            metrics.selected_manifests = list.manifests.len();
            metrics.manifest_bytes = list
                .manifests
                .values()
                .fold(size, |n, m| n.saturating_add(m.size));
        },
    )
    .await?;
    // Keep the two-input bound used to prove decimal SUM cannot wrap.
    let max_rows = if plan.join {
        u64::from(MAX_ROWS)
    } else {
        MAX_SCAN_ROWS as u64
    };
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
    let mut files = Vec::new();
    for (path, deleted) in masks {
        let (source, claim, _) = verified.data_source(&path)?;
        files.push(File {
            path,
            source,
            rows: claim.rows,
            deleted: deleted.into_iter().collect(),
        });
    }
    Ok(Scan {
        files,
        projection,
        budget,
        max_rows,
        metrics,
        ..Default::default()
    })
}

impl Scan {
    pub(in crate::iceberg) fn metrics(mut self) -> Metrics {
        self.metrics.read_bytes = self.budget.bytes.load(Ordering::Relaxed);
        self.metrics.reads = self.budget.requests.load(Ordering::Relaxed);
        self.metrics
    }

    // Requests identify an input and a forward-only cursor. Only the server
    // chooses the path, physical ranges, and generation for each group.
    pub(in crate::iceberg) async fn next(
        &mut self,
        store: &Store,
        cursor: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        let cursor = self
            .cursors
            .get_mut(cursor)
            .ok_or_else(|| unsupported("Invalid scan cursor"))?;
        while let Some(file) = self.files.get(cursor.index) {
            if cursor.open.is_none() {
                let (footer, offset, tail) =
                    physical::footer(store, &file.source, &file.path, None).await?;
                let bytes = footer.clone();
                let fields = self.projection.clone();
                let rows = file.rows;
                let selected =
                    physical::decode(&file.path, move || inspect(&bytes, offset, rows, &fields))
                        .await?;
                self.metrics.groups += selected.total;
                if !selected.groups.is_empty() {
                    self.metrics.selected_files += 1;
                }
                cursor.open = Some(Open {
                    groups: selected.groups.into_iter(),
                    footer,
                    tail,
                });
            }
            let Some(open) = &mut cursor.open else {
                return Err(unsupported("Missing scan state"));
            };
            let Some(group) = open.groups.next() else {
                cursor.index += 1;
                cursor.open = None;
                continue;
            };
            let count = group.rows.end - group.rows.start;
            cursor.rows = cursor.rows.saturating_add(count);
            cursor.expanded = cursor.expanded.saturating_add(group.expanded);
            if cursor.rows > self.max_rows || cursor.expanded > 64 << 20 {
                return Err(unsupported(
                    "Query exceeds the selected row or expanded column budget",
                ));
            }
            // Send the footer once per opened file. Each following group reuses
            // the same parsed metadata but owns only its projected chunks.
            let mut bytes = Vec::new();
            if open.footer.is_empty() {
                bytes.extend_from_slice(&0u64.to_le_bytes());
            } else {
                bytes.extend_from_slice(&file.source.size.to_le_bytes());
                bytes.extend_from_slice(&(open.footer.len() as u32).to_le_bytes());
                bytes.extend_from_slice(&std::mem::take(&mut open.footer));
            }
            bytes.extend_from_slice(&group.index.to_le_bytes());
            // Ordinals are physical positions in the original file, including
            // groups that pruning skipped. The decoder sees one group at a time.
            let start = file.deleted.partition_point(|i| *i < group.rows.start);
            let end = file.deleted.partition_point(|i| *i < group.rows.end);
            bytes.extend_from_slice(&((end - start) as u32).to_le_bytes());
            for pos in &file.deleted[start..end] {
                bytes.extend_from_slice(&((*pos - group.rows.start) as u32).to_le_bytes());
            }
            let limit = || unsupported("Query exceeds worker input budget");
            for range in group.columns {
                let start = range.start;
                let len = usize::try_from(range.end - start).map_err(|_| limit())?;
                if len > MAX_TRANSFER || self.transferred + bytes.len() + len + 12 > MAX_TRANSFER {
                    return Err(limit());
                }
                let tail_start = file.source.size - open.tail.len() as u64;
                let chunk = if start >= tail_start {
                    open.tail
                        .slice((start - tail_start) as usize..(range.end - tail_start) as usize)
                } else {
                    file.source.read(store, &file.path, range).await?
                };
                bytes.extend_from_slice(&start.to_le_bytes());
                bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
                bytes.extend_from_slice(&chunk);
            }
            self.transferred += bytes.len() + 4;
            if self.transferred > MAX_TRANSFER {
                return Err(limit());
            }
            self.metrics.selected_groups += 1;
            self.metrics.selected_rows += count;
            self.metrics.peak_group_bytes = self.metrics.peak_group_bytes.max(bytes.len());
            return Ok(bytes);
        }
        Ok(Vec::new())
    }
}
