//! Per-input scan of a retained snapshot. Only Crab opens storage objects.
mod predicates;
use crab_server_sql_protocol::{MAX_SUM_ROWS, MAX_TRANSFER, ScanPlan};
use predicates::Filter;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, stream::FuturesOrdered};
use parquet::file::metadata::ParquetMetaDataReader;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

use super::{
    super::{
        metadata::Snapshot,
        preview::{MAX_ROWS, unsupported},
    },
    CatalogError, TableMetadata, check_snapshot, deletes, key, lineage,
    manifest_cache::Index,
    physical, scan_manifests,
    source::{Source, Validator},
    tree,
};

// DataFusion consumes one frame at a time. Bound total I/O separately
// from the resident frame and decompression limits.
const MAX_READ: u64 = 1 << 30;
// Only independent distributed scans can spend the larger streaming allowance.
// Neither a local fallback nor the two sides of a join inherit it.
const INDEPENDENT_READ: u64 = 2 << 30;
const MAX_DELETES: u64 = 1_000_000;
const MAX_REQUESTS: u64 = 16_384;
const MAX_EXPANDED: u64 = 64 << 20;

#[derive(Default)]
pub(super) struct Budget {
    bytes: AtomicU64,
    requests: AtomicU64,
    scan_limit: AtomicU64,
}

impl Budget {
    pub(super) fn charge(&self, len: u64) -> Result<(), CatalogError> {
        // Delete validation can retain data across files. It keeps its
        // smaller limit until masks are finalized and streaming begins.
        let (limit, requests) = match self.scan_limit.load(Ordering::Relaxed) {
            0 => (MAX_TRANSFER as u64, 2048),
            bytes => (bytes, MAX_REQUESTS),
        };
        if self.requests.fetch_add(1, Ordering::Relaxed) >= requests
            || len > limit
            || self.bytes.fetch_add(len, Ordering::Relaxed) > limit - len
        {
            return Err(unsupported("Query exceeds the data and delete read budget"));
        }
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "IcebergScan"))]
pub(crate) struct Metrics {
    manifests: usize,
    selected_manifests: usize,
    manifest_bytes: u64,
    manifest_version_hits: u64,
    prefetched_groups: usize,
    peak_window_bytes: usize,
    runtime_filter: bool,
    remote_groups: usize,
    remote_tasks: usize,
    pub(in crate::iceberg) remote_reducers: usize,
    reused_tasks: usize,
    pub(in crate::iceberg) exchange_bytes: usize,
    // Only map receipts carry bucket counts. Aggregated client metrics
    // never copy the per-slot routing data into the public scan summary.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(skip))]
    pub(in crate::iceberg) bucket_rows: Vec<u32>,
    checkpoint_bytes: usize,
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

impl Metrics {
    pub(in crate::iceberg) fn include(
        &mut self,
        part: Self,
        remote: bool,
        replayed: bool,
        reused: bool,
        bytes: usize,
    ) {
        self.files += part.files;
        self.manifests += part.manifests;
        self.selected_manifests += part.selected_manifests;
        self.manifest_bytes += part.manifest_bytes;
        self.manifest_version_hits += part.manifest_version_hits;
        self.prefetched_groups += part.prefetched_groups;
        self.peak_window_bytes = self.peak_window_bytes.max(part.peak_window_bytes);
        self.peak_group_bytes = self.peak_group_bytes.max(part.peak_group_bytes);
        self.selected_files += part.selected_files;
        self.groups += part.groups;
        self.selected_groups += part.selected_groups;
        self.selected_rows += part.selected_rows;
        self.read_bytes += part.read_bytes;
        self.reads += part.reads;
        self.remote_tasks += usize::from(remote);
        self.reused_tasks += usize::from(reused);
        self.task_replays += usize::from(replayed);
        if remote {
            self.remote_groups += part.selected_groups;
            self.remote_bytes += bytes;
        }
        self.exchange_bytes += part.exchange_bytes;
        self.checkpoint_bytes += bytes;
    }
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
    deleted: roaring::RoaringTreemap,
}

struct Open {
    groups: std::vec::IntoIter<Group>,
    footer: Bytes,
    tail: Bytes,
}

impl File {
    async fn open(
        &self,
        store: &Store,
        projection: &Arc<Projection>,
        metrics: &mut Metrics,
    ) -> Result<Open, CatalogError> {
        let (footer, offset, tail) =
            physical::footer(store, &self.source, &self.path, None).await?;
        let bytes = footer.clone();
        let fields = projection.clone();
        let rows = self.rows;
        let selected =
            physical::decode(&self.path, move || inspect(&bytes, offset, rows, &fields)).await?;
        metrics.groups += selected.total;
        if !selected.groups.is_empty() {
            metrics.selected_files += 1;
        }
        Ok(Open {
            groups: selected.groups.into_iter(),
            footer,
            tail,
        })
    }
}

#[derive(Default)]
struct Cursor {
    index: usize,
    open: Option<Open>,
    ready: VecDeque<Vec<u8>>,
    rows: u64,
}

#[derive(Default)]
pub(in crate::iceberg) struct Scan {
    files: Vec<File>,
    projection: Arc<Projection>,
    budget: Arc<Budget>,
    max_rows: u64,
    cursors: [Cursor; 2],
    transferred: u64,
    prefetch: bool,
    metrics: Metrics,
}

#[derive(Default)]
pub(super) struct Planner {
    projection: Arc<Projection>,
    metrics: Metrics,
    files: Vec<File>,
    budget: Arc<Budget>,
    seen: BTreeSet<[u8; 32]>,
    ranges: Vec<(u64, u64)>,
    path_bytes: usize,
}

impl Planner {
    pub(super) fn select(&mut self, metadata: &TableMetadata, list: &mut super::References) {
        self.metrics.manifests = list.manifests.len();
        let possible = |path: &String, spec| {
            list.summaries.get(path).is_none_or(|fields| {
                self.projection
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
        self.metrics.selected_manifests = list.manifests.len();
        self.metrics.manifest_bytes = list
            .manifests
            .values()
            .fold(list.encoded_bytes, |n, m| n.saturating_add(m.size));
    }

    // Keep only compact scan inputs between data manifests. Check identity
    // and row allocation across pages even for partition-pruned files.
    pub(super) fn page(
        &mut self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        root: &str,
        metadata: &TableMetadata,
        live: std::collections::BTreeMap<String, lineage::File<'_>>,
    ) -> Result<(), CatalogError> {
        self.metrics.files += live.len();
        for (path, file) in live {
            let object = key(repository, layout, root, &path)?;
            if !self.seen.insert(*blake3::hash(path.as_bytes()).as_bytes()) {
                return Err(super::invalid(&path, "Repeated Iceberg file in snapshot"));
            }
            if let Some(first) = file.first {
                self.ranges.push((first, first + file.claim.rows));
            }
            if !self
                .projection
                .filters
                .iter()
                .all(|f| f.partition(&metadata.partition_specs, &file.record.partition))
            {
                continue;
            }
            self.path_bytes += path.len() + object.as_ref().len();
            if self.path_bytes > 16 << 20 {
                return Err(unsupported("Query exceeds the scan path budget"));
            }
            let mut source = Source::new(layout.store(), object, file.claim.size);
            source.scan = Some(self.budget.clone());
            self.files.push(File {
                path,
                source: Arc::new(source),
                rows: file.claim.rows,
                deleted: Default::default(),
            });
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(in crate::iceberg) struct Estimate {
    bytes: String,
    rows: String,
    files: usize,
    manifests: usize,
    selected_manifests: usize,
}

impl Default for Estimate {
    fn default() -> Self {
        Self {
            bytes: "0".into(),
            rows: "0".into(),
            files: 0,
            manifests: 0,
            selected_manifests: 0,
        }
    }
}

struct Candidates {
    planner: Planner,
    paths: BTreeMap<String, super::Manifest>,
    index: BTreeMap<String, super::VerifiedManifest>,
}

impl Candidates {
    async fn open(
        repository: Uuid,
        layout: &StoreLayout<Store>,
        metadata: &TableMetadata,
        snapshot: &Snapshot,
        schema: &Value,
        plan: &ScanPlan,
        cache: &Index,
    ) -> Result<Self, CatalogError> {
        let root = tree::table_location(repository, metadata.table_uuid);
        let mut planner = Planner {
            projection: Arc::new(Projection::new(schema, plan)?),
            ..Default::default()
        };
        let (paths, index) = scan_manifests(
            repository,
            layout,
            &root,
            metadata,
            snapshot,
            cache,
            Some(&mut planner),
        )
        .await?;
        let ranges = &mut planner.ranges;
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(CatalogError::BadRequest(
                "Overlapping Iceberg row IDs".into(),
            ));
        }
        Ok(Self {
            planner,
            paths,
            index,
        })
    }

    fn live(
        &mut self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        metadata: &TableMetadata,
        snapshot: &Snapshot,
    ) -> Result<BTreeMap<String, lineage::File<'_>>, CatalogError> {
        let root = tree::table_location(repository, metadata.table_uuid);
        let upper = metadata.next_row_id.unwrap_or(i64::MAX);
        let Self {
            paths,
            index,
            planner,
        } = self;
        let projection = &planner.projection;
        let mut live = check_snapshot(snapshot, &*paths, index, upper)?;
        // Check ownership before removing even an impossible candidate. Delete
        // files stay in scope until the shared sequence and partition checks run.
        for manifest in index.values() {
            for path in manifest.references.files.keys() {
                key(repository, layout, &root, path)?;
            }
        }
        planner.metrics.files = live.values().filter(|f| f.claim.content == 0).count();
        live.retain(|_, file| {
            file.claim.content != 0
                || projection
                    .filters
                    .iter()
                    .all(|f| f.partition(&metadata.partition_specs, &file.record.partition))
        });
        Ok(live)
    }
}

// Stop at manifest and partition pruning. Reading delete masks, Parquet
// footers or column chunks would spend the scan budget just to quote it.
pub(in crate::iceberg) async fn estimate(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    snapshot: &Snapshot,
    schema: &Value,
    plan: &ScanPlan,
    cache: &Index,
) -> Result<Estimate, CatalogError> {
    let mut candidates =
        Candidates::open(repository, layout, metadata, snapshot, schema, plan, cache).await?;
    let mut bytes = 0u128;
    let mut rows = 0u128;
    let mut files = 0;
    let mut include = |size: u64, count: u64| {
        bytes += u128::from(size);
        rows += u128::from(count);
        files += 1;
    };
    for file in &candidates.planner.files {
        include(file.source.size, file.rows);
    }
    if !candidates.index.is_empty() {
        for file in candidates
            .live(repository, layout, metadata, snapshot)?
            .values()
            .filter(|f| f.claim.content == 0)
        {
            include(file.claim.size, file.claim.rows);
        }
    }
    let metrics = candidates.planner.metrics;
    Ok(Estimate {
        bytes: bytes.to_string(),
        rows: rows.to_string(),
        files,
        manifests: metrics.manifests,
        selected_manifests: metrics.selected_manifests,
    })
}

pub(in crate::iceberg) async fn plan_scan(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    snapshot: &Snapshot,
    schema: &Value,
    plan: &ScanPlan,
    cache: &Index,
) -> Result<Scan, CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    let mut candidates =
        Candidates::open(repository, layout, metadata, snapshot, schema, plan, cache).await?;
    let mut files = std::mem::take(&mut candidates.planner.files);
    let budget = candidates.planner.budget.clone();
    // Keep the two-input bound used to prove decimal SUM cannot wrap.
    let max_rows = if plan.join {
        u64::from(MAX_ROWS)
    } else {
        MAX_SUM_ROWS
    };
    if !candidates.index.is_empty() {
        let upper = metadata.next_row_id.unwrap_or(i64::MAX);
        let live = candidates.live(repository, layout, metadata, snapshot)?;
        let mut deletes = 0u64;
        for file in live.values() {
            if file.claim.content != 0 {
                deletes = deletes.saturating_add(file.claim.rows)
            }
            if let Some(vector) = &file.vector {
                deletes = deletes.saturating_add(vector.cardinality)
            }
        }
        if deletes > MAX_DELETES {
            return Err(unsupported("Query exceeds the delete row budget"));
        }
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
        // One equality key may match millions of rows. Keep the bitmap
        // compressed until writing the bounded frame for a selected group.
        for (path, deleted) in masks {
            let (source, claim, _) = verified.data_source(&path)?;
            files.push(File {
                path,
                source,
                rows: claim.rows,
                deleted,
            });
        }
    } else {
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    }
    let Planner {
        mut metrics,
        projection,
        ..
    } = candidates.planner;
    let (hits, avoided) = cache.reuse();
    metrics.manifest_version_hits = hits;
    metrics.manifest_bytes -= avoided;
    budget.scan_limit.store(MAX_READ, Ordering::Relaxed);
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

// Each cursor can demand one oversized group. Bound their aggregate I/O
// across workers sharing a process so range bursts leave room for Cell
// commits and lease renewals. Ordinary prefetch windows stay independent.
static LARGE_READS: Semaphore = Semaphore::const_new(MAX_TRANSFER);

async fn reserve_window(
    pool: &Semaphore,
    size: usize,
) -> Result<Option<SemaphorePermit<'_>>, CatalogError> {
    if size <= WINDOW {
        return Ok(None);
    }
    // The frame check in next bounds this reservation by MAX_TRANSFER.
    let permit = pool
        .acquire_many(size as u32)
        .await
        .map_err(|_| CatalogError::Unavailable("Scan read admission closed".into()))?;
    Ok(Some(permit))
}

pub(in crate::iceberg) const PAGE_BYTES: usize = 1 << 20;

#[derive(Serialize, Deserialize)]
struct Assignment {
    path: String,
    size: u64,
    rows: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    mask: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validator: Option<Validator>,
    // Only a split file carries selected physical row-group ordinals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<u32>,
}

#[derive(Default, Serialize, Deserialize)]
pub(in crate::iceberg) struct Page(Vec<Assignment>);

impl Page {
    fn assign(&mut self, file: &File, groups: Vec<u32>, remaining: &mut usize) -> bool {
        let Ok(validator) = file.source.validator() else {
            return false;
        };
        // Peers reopen a shared file. Its footer must belong to the generation
        // that supplied the group ordinals. Otherwise verify the full plan.
        if !groups.is_empty() && validator.is_none() {
            return false;
        }
        let mut mask = Vec::new();
        if !file.deleted.is_empty() {
            let size = file.deleted.serialized_size().div_ceil(3) * 4;
            let Some(left) = remaining.checked_sub(size) else {
                return false;
            };
            *remaining = left;
            if file.deleted.serialize_into(&mut mask).is_err() {
                return false;
            }
        }
        self.0.push(Assignment {
            path: file.path.clone(),
            size: file.source.size,
            rows: file.rows,
            mask: STANDARD.encode(mask),
            validator,
            groups,
        });
        true
    }

    // A peer may queue for the process read budget on every demand.
    // Allow multi-window assignments time to finish before replaying them.
    pub(in crate::iceberg) fn exceeds_read_window(&self) -> bool {
        self.0
            .iter()
            .fold(0u64, |sum, f| sum.saturating_add(f.size))
            > MAX_TRANSFER as u64
    }
}

impl Scan {
    pub(in crate::iceberg) fn pages(&self, slots: &[usize], count: usize) -> Vec<Page> {
        let mut pages: Vec<_> = (0..count).map(|_| Page::default()).collect();
        let mut remaining = vec![PAGE_BYTES; count];
        let mut files = self.files.iter();
        let mut slots = slots.iter().copied();
        if let Some(open) = &self.cursors[0].open {
            let Some(file) = files.next() else {
                return Vec::new();
            };
            let mut groups = vec![Vec::new(); count];
            for group in open.groups.as_slice() {
                let Some(slot) = slots.next() else {
                    return Vec::new();
                };
                groups[slot].push(group.index);
            }
            for (slot, indices) in groups.into_iter().enumerate() {
                if !indices.is_empty() && !pages[slot].assign(file, indices, &mut remaining[slot]) {
                    return Vec::new();
                }
            }
        }
        if slots.len() != files.len() {
            return Vec::new();
        }
        for (file, slot) in files.zip(slots) {
            if !pages[slot].assign(file, Vec::new(), &mut remaining[slot]) {
                return Vec::new();
            }
        }
        pages
    }

    pub(in crate::iceberg) async fn from_page(
        repository: Uuid,
        layout: &StoreLayout<Store>,
        table: Uuid,
        schema: &Value,
        plan: &ScanPlan,
        page: Page,
        count: usize,
    ) -> Result<Self, CatalogError> {
        let root = tree::table_location(repository, table);
        let mut scan = Self {
            projection: Arc::new(Projection::new(schema, plan)?),
            max_rows: MAX_SUM_ROWS / count as u64,
            prefetch: plan.prefetch,
            ..Default::default()
        };
        let limit = if plan.independent() {
            INDEPENDENT_READ
        } else {
            MAX_READ
        };
        scan.budget.scan_limit.store(limit, Ordering::Relaxed);
        for Assignment {
            path,
            size,
            rows,
            mask,
            validator,
            groups,
        } in page.0
        {
            let object = key(repository, layout, &root, &path)?;
            let mut source = Source::new(layout.store(), object, size);
            source.scan = Some(scan.budget.clone());
            if let Some(validator) = validator {
                source.pin(validator)?;
            }
            let deleted = if mask.is_empty() {
                Default::default()
            } else {
                let invalid = || unsupported("Invalid Iceberg delete assignment");
                let data = STANDARD.decode(mask).map_err(|_| invalid())?;
                let mut input = data.as_slice();
                let bitmap =
                    roaring::RoaringTreemap::deserialize_from(&mut input).map_err(|_| invalid())?;
                if !input.is_empty() || bitmap.max().is_some_and(|pos| pos >= rows) {
                    return Err(invalid());
                }
                bitmap
            };
            let file = File {
                path,
                source: Arc::new(source),
                rows,
                deleted,
            };
            if !groups.is_empty() {
                if !scan.files.is_empty()
                    || !plan.independent()
                    || file.source.validator().ok().flatten().is_none()
                {
                    return Err(unsupported("Invalid shared file assignment"));
                }
                let mut open = file
                    .open(layout.store(), &scan.projection, &mut Metrics::default())
                    .await?;
                let mut expected = groups.into_iter().peekable();
                open.groups = open
                    .groups
                    .filter(|g| expected.next_if_eq(&g.index).is_some())
                    .collect::<Vec<_>>()
                    .into_iter();
                if expected.next().is_some() {
                    return Err(unsupported("Invalid row group assignment"));
                }
                scan.cursors[0].open = Some(open);
            } else {
                scan.metrics.files += 1;
            }
            scan.files.push(file);
        }
        Ok(scan)
    }

    pub(in crate::iceberg) fn comparison_limit(&self) {
        // Each side has a separate stream. Keep the request, memory and
        // spill caps while allowing a longer background scan.
        self.budget.scan_limit.store(4 << 30, Ordering::Relaxed);
    }

    pub(in crate::iceberg) fn background_limit(&self, count: usize) {
        // At maximum width a 1 TiB projected scan has 64 GiB per slot.
        // Leave room for footers, frame headers and uneven file placement.
        let limit = (72u64 << 30).min((1152u64 << 30) / count as u64);
        self.budget.scan_limit.store(limit, Ordering::Relaxed);
    }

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

    pub(in crate::iceberg) fn join_limit(&mut self, other: &Self) {
        // A small dimension leaves room for a larger probe. Charge the
        // worst-case cross product, even when keys are completely skewed.
        let rows = other
            .files
            .iter()
            .fold(0u64, |n, f| n.saturating_add(f.rows));
        self.max_rows = self.max_rows.max(MAX_SUM_ROWS / rows.max(1));
    }

    // Inspect at most one dominant file. Keep its open cursor first so the
    // same footer and generation govern placement, local reads and replay.
    pub(in crate::iceberg) async fn split_groups(
        &mut self,
        store: &Store,
    ) -> Result<(), CatalogError> {
        let cost = |file: &File| u128::from(file.source.size) + 8 * u128::from(file.rows);
        let total = self.files.iter().map(cost).sum::<u128>();
        if let Some(index) = self
            .files
            .iter()
            .position(|file| cost(file) >= 2 * (total - cost(file)))
        {
            self.files[..=index].rotate_right(1);
            self.cursors[0].open = Some(
                self.files[0]
                    .open(store, &self.projection, &mut self.metrics)
                    .await?,
            );
        }
        Ok(())
    }

    pub(in crate::iceberg) fn workload(&self) -> Vec<(u64, u64)> {
        let mut files = self.files.iter();
        let mut units = Vec::new();
        if let Some(open) = &self.cursors[0].open {
            files.next();
            units.extend(open.groups.as_slice().iter().map(|g| {
                let bytes = g.columns.iter().map(|r| r.end - r.start).sum();
                (bytes, g.rows.end - g.rows.start)
            }));
        }
        units.extend(files.map(|file| (file.source.size, file.rows)));
        units
    }

    pub(in crate::iceberg) fn row_limit(&self) -> u64 {
        self.max_rows
    }

    pub(in crate::iceberg) fn fingerprint(&self, hash: &mut blake3::Hasher) {
        if let Some(open) = &self.cursors[0].open {
            // Whole-file reads may lack a provider validator. Larger files
            // must bind every range on every peer to the same generation.
            hash.update(blake3::hash(&open.tail).as_bytes());
            hash.update(blake3::hash(&open.footer).as_bytes());
        }
        hash.update(&(self.files.len() as u64).to_le_bytes());
        for file in &self.files {
            hash.update(&(file.path.len() as u64).to_le_bytes());
            hash.update(file.path.as_bytes());
            file.source.fingerprint(hash);
            hash.update(&file.source.size.to_le_bytes());
            hash.update(&file.rows.to_le_bytes());
            hash.update(&file.deleted.len().to_le_bytes());
            for pos in &file.deleted {
                hash.update(&pos.to_le_bytes());
            }
        }
    }

    // Apply the assignment only after delete validation. Retain the same
    // path order within each split for stable reads and file-relative masks.
    pub(in crate::iceberg) fn partition(
        &mut self,
        index: usize,
        count: usize,
        slots: Vec<usize>,
        independent: bool,
    ) {
        if independent {
            self.budget
                .scan_limit
                .store(INDEPENDENT_READ, Ordering::Relaxed);
        }
        self.max_rows /= count as u64;
        let mut slots = slots.into_iter();
        let mut files = std::mem::take(&mut self.files).into_iter();
        self.metrics.files = 0;
        if let Some(open) = &mut self.cursors[0].open {
            open.groups = open
                .groups
                .by_ref()
                .zip(&mut slots)
                .filter_map(|(group, slot)| (slot == index).then_some(group))
                .collect::<Vec<_>>()
                .into_iter();
            // Count shared metadata once. Even an empty assignment consumes
            // the first cursor before advancing to the whole files.
            if index == 0 {
                self.metrics.files = 1;
            } else {
                self.metrics.selected_files = 0;
                self.metrics.groups = 0;
            }
            self.files.extend(files.next());
        }
        for (file, slot) in files.zip(slots) {
            if slot == index {
                self.files.push(file);
                self.metrics.files += 1;
            }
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
        let cursor = self
            .cursors
            .get_mut(cursor)
            .ok_or_else(|| unsupported("Invalid scan cursor"))?;
        if let Some(group) = cursor.ready.pop_front() {
            return Ok(group);
        }
        while let Some(file) = self.files.get(cursor.index) {
            if cursor.open.is_none() {
                cursor.open = Some(
                    file.open(store, &self.projection, &mut self.metrics)
                        .await?,
                );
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
                let deleted = file.deleted.range_cardinality(group.rows.clone());
                if deleted > (MAX_TRANSFER / 4) as u64 {
                    return Err(unsupported("Query exceeds the delete mask frame budget"));
                }
                let header = if open.footer.is_empty() {
                    16
                } else {
                    20 + open.footer.len()
                };
                let limit = || unsupported("Query exceeds worker input budget");
                let length = group
                    .columns
                    .iter()
                    .try_fold(header + deleted as usize * 4, |n, r| {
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
                if length > MAX_TRANSFER
                    || self.transferred + length as u64 + 4
                        > self.budget.scan_limit.load(Ordering::Relaxed)
                {
                    return Err(limit());
                }
                let group = open.groups.next().ok_or_else(limit)?;
                self.transferred += length as u64 + 4;
                size += length;
                let count = group.rows.end - group.rows.start;
                cursor.rows = cursor.rows.saturating_add(count);
                // The worker drops each row-group reader before requesting
                // the next. Prefetched groups remain encoded on the server.
                if cursor.rows > self.max_rows
                    || group.expanded > MAX_EXPANDED
                    || count > u64::from(u32::MAX)
                {
                    return Err(unsupported(
                        "Query exceeds the selected row or expanded column budget",
                    ));
                }
                self.metrics.selected_groups += 1;
                self.metrics.selected_rows += count;
                self.metrics.peak_group_bytes = self.metrics.peak_group_bytes.max(length);
                window.push((group, deleted, std::mem::take(&mut open.footer), length));
            }
            self.metrics.prefetched_groups += window.len() - 1;
            self.metrics.peak_window_bytes = self.metrics.peak_window_bytes.max(size);
            let reservation = reserve_window(&LARGE_READS, size).await?;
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
            // No permit crosses a worker handoff or another cursor demand.
            drop(reservation);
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
                bytes.extend_from_slice(&(deleted as u32).to_le_bytes());
                // Positions in the source file include any skipped groups.
                if deleted != 0 {
                    let mut offsets = file.deleted.iter();
                    offsets.advance_to(group.rows.start);
                    for pos in offsets.take(deleted as usize) {
                        bytes.extend_from_slice(&((pos - group.rows.start) as u32).to_le_bytes());
                    }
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
async fn large_reads_queue_by_bytes_and_release_on_cancellation() {
    let pool = Semaphore::new(MAX_TRANSFER);
    let first = reserve_window(&pool, MAX_TRANSFER / 2).await.unwrap();
    let second = reserve_window(&pool, WINDOW + 1).await.unwrap();
    {
        let mut waiting = std::pin::pin!(reserve_window(&pool, MAX_TRANSFER));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        assert!(reserve_window(&pool, WINDOW).await.unwrap().is_none());
    }
    assert_eq!(pool.available_permits(), MAX_TRANSFER / 2 - WINDOW - 1);
    drop(second);
    let next = reserve_window(&pool, MAX_TRANSFER / 2).await.unwrap();
    assert_eq!(pool.available_permits(), 0);
    drop((first, next));
    assert_eq!(pool.available_permits(), MAX_TRANSFER);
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
        deleted: Default::default(),
    };
    let mut scan = Scan {
        files: vec![file],
        prefetch: true,
        max_rows: 5,
        ..Default::default()
    };
    scan.budget.scan_limit.store(MAX_READ, Ordering::Relaxed);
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
