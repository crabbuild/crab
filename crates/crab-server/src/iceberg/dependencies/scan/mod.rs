//! Per-input scan of a retained snapshot. Only Crab opens storage objects.
mod predicates;
use predicates::Filter;

use std::{
    collections::{BTreeSet, VecDeque},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, stream::FuturesOrdered};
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
    CatalogError, TableMetadata, check_snapshot, deletes, key, lineage,
    manifest_cache::Index,
    physical, scan_manifests,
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
    manifest_version_hits: u64,
    prefetched_groups: usize,
    peak_window_bytes: usize,
    runtime_filter: bool,
    remote_groups: usize,
    remote_bytes: usize,
    task_replays: usize,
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
    join_field: Option<i32>,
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
            if plan
                .join_key
                .as_deref()
                .is_some_and(|key| field["name"] == key)
                && matches!(field["type"].as_str(), Some("int" | "long"))
            {
                projection.join_field = Some(id);
            }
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
    ready: VecDeque<Vec<u8>>,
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
    prefetch: bool,
    metrics: Metrics,
}

pub(in crate::iceberg) async fn plan_scan(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    snapshot: &Snapshot,
    schema: &Value,
    plan: &ScanPlan,
    cache: Option<&std::path::Path>,
) -> Result<Scan, CatalogError> {
    let cache = Index::open(cache).await;
    let mut metrics = Metrics::default();
    let root = tree::table_location(repository, metadata.table_uuid);
    let projection = Arc::new(Projection::new(schema, plan)?);
    let (paths, index) = scan_manifests(
        repository,
        layout,
        &root,
        metadata,
        snapshot,
        (MAX_ENTRIES, &cache),
        |list, size| {
            metrics.manifests = list.manifests.len();
            let possible = |path: &String, spec| {
                list.summaries.get(path).is_none_or(|fields| {
                    projection
                        .filters
                        .iter()
                        .all(|f| f.manifest(&metadata.partition_specs, spec, fields))
                })
            };
            // An unpartitioned equality delete has no identity summary and
            // stays global. Every surviving v3 delete manifest can name a
            // vector target anywhere in its own spec, even in a mixed file.
            let targets: BTreeSet<_> = list
                .manifests
                .iter()
                .filter(|(path, m)| {
                    metadata.format_version == 3 && m.content == 1 && possible(path, m.spec_id)
                })
                .map(|(_, m)| m.spec_id)
                .collect();
            list.manifests.retain(|path, m| {
                (m.content == 0 && targets.contains(&m.spec_id)) || possible(path, m.spec_id)
            });
            metrics.selected_manifests = list.manifests.len();
            metrics.manifest_bytes = list
                .manifests
                .values()
                .fold(size, |n, m| n.saturating_add(m.size));
        },
    )
    .await?;
    let (hits, avoided) = cache.reuse();
    metrics.manifest_version_hits = hits;
    metrics.manifest_bytes -= avoided;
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
        prefetch: plan.prefetch,
        metrics,
        ..Default::default()
    })
}

// Parallel reads are reassembled in projection order. A cursor queues at
// most four groups and two MiB of group data, or one larger demand group.
const WINDOW: usize = 2 << 20;
const PARALLEL: usize = 4;

impl Scan {
    pub(in crate::iceberg) fn restrict(
        &mut self,
        lower: i64,
        upper: i64,
    ) -> Result<(), CatalogError> {
        // An empty table has no snapshot, hence no bound join field.
        if self.files.is_empty() {
            return Ok(());
        }
        let projection =
            Arc::get_mut(&mut self.projection).ok_or_else(|| unsupported("Scan already active"))?;
        let id = projection
            .join_field
            .ok_or_else(|| unsupported("Invalid join key"))?;
        if lower > upper || self.metrics.runtime_filter || self.metrics.groups != 0 {
            return Err(unsupported("Invalid join bounds"));
        }
        self.metrics.runtime_filter = true;
        projection.filters.extend(Filter::range(id, lower, upper));
        Ok(())
    }

    // Only cut between files. Each side starts with its own Parquet footer.
    // Plan by rows, then charge actual framed bytes at the transport boundary.
    pub(in crate::iceberg) fn split(&self) -> Option<usize> {
        if self.files.len() < 2 {
            return None;
        }
        let total = self
            .files
            .iter()
            .fold(0u64, |n, f| n.saturating_add(f.rows));
        let mut prefix = 0u64;
        for (i, file) in self.files.iter().enumerate() {
            prefix = prefix.saturating_add(file.rows);
            if prefix >= total / 2 {
                return Some((i + 1).min(self.files.len() - 1));
            }
        }
        None
    }

    pub(in crate::iceberg) fn completed(&mut self, groups: usize, bytes: usize, remote: bool) {
        self.metrics.remote_bytes += bytes;
        if remote {
            self.metrics.remote_groups += groups;
        } else {
            self.metrics.task_replays += 1;
        }
    }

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
        self.next_until(store, cursor, self.files.len()).await
    }

    pub(in crate::iceberg) async fn next_until(
        &mut self,
        store: &Store,
        cursor: usize,
        end: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        let cursor = self
            .cursors
            .get_mut(cursor)
            .ok_or_else(|| unsupported("Invalid scan cursor"))?;
        if let Some(group) = cursor.ready.pop_front() {
            return Ok(group);
        }
        while cursor.index < end
            && let Some(file) = self.files.get(cursor.index)
        {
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
            if open.groups.len() == 0 {
                cursor.index += 1;
                cursor.open = None;
                continue;
            }
            let mut window = Vec::new();
            let mut size = 0;
            while let Some(group) = open.groups.as_slice().first() {
                let start = file.deleted.partition_point(|i| *i < group.rows.start);
                let end = file.deleted.partition_point(|i| *i < group.rows.end);
                let header = if open.footer.is_empty() {
                    16
                } else {
                    20 + open.footer.len()
                };
                let limit = || unsupported("Query exceeds worker input budget");
                let length = group
                    .columns
                    .iter()
                    .try_fold(header + (end - start) * 4, |n, r| {
                        n.checked_add(12)?
                            .checked_add(usize::try_from(r.end - r.start).ok()?)
                    })
                    .ok_or_else(limit)?;
                if !window.is_empty()
                    && (!self.prefetch
                        || window.len() == PARALLEL
                        || length > WINDOW.saturating_sub(size))
                {
                    break;
                }
                if length > MAX_TRANSFER || self.transferred + length + 4 > MAX_TRANSFER {
                    return Err(limit());
                }
                let group = open.groups.next().ok_or_else(limit)?;
                self.transferred += length + 4;
                size += length;
                let count = group.rows.end - group.rows.start;
                cursor.rows = cursor.rows.saturating_add(count);
                cursor.expanded = cursor.expanded.saturating_add(group.expanded);
                if cursor.rows > self.max_rows || cursor.expanded > 64 << 20 {
                    return Err(unsupported(
                        "Query exceeds the selected row or expanded column budget",
                    ));
                }
                self.metrics.selected_groups += 1;
                self.metrics.selected_rows += count;
                self.metrics.peak_group_bytes = self.metrics.peak_group_bytes.max(length);
                window.push((group, start..end, std::mem::take(&mut open.footer), length));
            }
            self.metrics.prefetched_groups += window.len() - 1;
            self.metrics.peak_window_bytes = self.metrics.peak_window_bytes.max(size);
            let tail = &open.tail;
            // One bounded queue for both cross-group and cross-column reads.
            // Futures live inside the request so cancellation drops all I/O.
            let mut pending = FuturesOrdered::new();
            let mut chunks = Vec::new();
            for (group, ..) in &window {
                for range in group.columns.iter().cloned() {
                    pending.push_back(async move {
                        let base = file.source.size - tail.len() as u64;
                        if range.start >= base {
                            Ok(tail
                                .slice((range.start - base) as usize..(range.end - base) as usize))
                        } else {
                            file.source.read(store, &file.path, range).await
                        }
                    });
                    if pending.len() == PARALLEL
                        && let Some(chunk) = pending.next().await
                    {
                        chunks.push(chunk?);
                    }
                }
            }
            while let Some(chunk) = pending.next().await {
                chunks.push(chunk?);
            }
            let mut chunks = chunks.into_iter();
            for (group, deleted, footer, length) in window {
                let mut bytes = Vec::with_capacity(length);
                if footer.is_empty() {
                    bytes.extend_from_slice(&0u64.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&file.source.size.to_le_bytes());
                    bytes.extend_from_slice(&(footer.len() as u32).to_le_bytes());
                    bytes.extend_from_slice(&footer);
                }
                bytes.extend_from_slice(&group.index.to_le_bytes());
                bytes.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
                // Positions in the source file include any skipped groups.
                for pos in &file.deleted[deleted] {
                    bytes.extend_from_slice(&((*pos - group.rows.start) as u32).to_le_bytes());
                }
                for range in group.columns {
                    let chunk = chunks
                        .next()
                        .ok_or_else(|| unsupported("Missing column range"))?;
                    bytes.extend_from_slice(&range.start.to_le_bytes());
                    bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
                    bytes.extend_from_slice(&chunk);
                }
                cursor.ready.push_back(bytes);
            }
            return cursor
                .ready
                .pop_front()
                .ok_or_else(|| unsupported("Empty scan window"));
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
#[tokio::test]
async fn prefetch_overlaps_four_ranges_and_delivers_in_order() {
    use super::versions::Provider;
    let provider = Arc::new(Provider::paused());
    let store = Store::new(provider.clone());
    let path = object_store::path::Path::from("tables/t/data/part.parquet");
    store
        .put(&path, Bytes::from_static(b"abcde"))
        .await
        .unwrap();
    let file = File {
        path: path.to_string(),
        source: Arc::new(Source::new(&store, path, 5)),
        rows: 5,
        deleted: Vec::new(),
    };
    let mut scan = Scan {
        files: vec![file],
        prefetch: true,
        max_rows: 5,
        ..Default::default()
    };
    scan.cursors[0].open = Some(Open {
        groups: (0..5u64)
            .map(|i| Group {
                index: i as u32,
                rows: i..i + 1,
                columns: std::iter::once(i..i + 1).collect(),
                expanded: 1,
            })
            .collect::<Vec<_>>()
            .into_iter(),
        footer: Bytes::from_static(b"footer"),
        tail: Bytes::new(),
    });
    // Hold reads at the provider. All four must have started before
    // the first completes, and the fifth must wait for the next window.
    {
        let first = scan.next(&store, 0);
        tokio::pin!(first);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert_eq!(provider.take_requests(), (4, 0));
        provider.gate.as_ref().unwrap().add_permits(5);
        assert_eq!(first.await.unwrap().last(), Some(&b'a'));
    }
    for expected in b"bcd" {
        assert_eq!(scan.next(&store, 0).await.unwrap().last(), Some(expected));
    }
    assert_eq!(provider.take_requests(), (0, 0));
    assert_eq!(scan.next(&store, 0).await.unwrap().last(), Some(&b'e'));
    assert_eq!(provider.take_requests(), (1, 0));
}
