use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{parquet::GroupQuery, *};
use crate::api::{dataset_timing::Phase, decode_hex};

const SOURCE_BUDGET: u64 = 32 * 1024 * 1024;
const METADATA_BUDGET: u64 = 24 * 1024 * 1024;
const RANGE_BUDGET: usize = 96;
const METADATA_OBJECT_BUDGET: usize = 48;
const GROUP_BUDGET: usize = 16;
const RESPONSE_BYTES: usize = 4 * 1024 * 1024 - 1024;
const CURSOR_TTL: u64 = 15 * 60;

pub(in crate::api::datasets) struct Query {
    pub(in crate::api::datasets) offset: Option<u64>,
    pub(in crate::api::datasets) columns: Option<String>,
    pub(in crate::api::datasets) cursor: Option<String>,
    pub(in crate::api::datasets) length: usize,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    query: [u8; 32],
    offset: u64,
    expires: u64,
}

pub(super) struct ReadBudget {
    pub(super) full: bool,
    pub(super) bytes: u64,
    ranges: usize,
    groups: usize,
    metadata: u64,
    metadata_objects: usize,
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self {
            full: false,
            bytes: SOURCE_BUDGET,
            ranges: RANGE_BUDGET,
            groups: GROUP_BUDGET,
            metadata: METADATA_BUDGET,
            metadata_objects: METADATA_OBJECT_BUDGET,
        }
    }
}

impl ReadBudget {
    pub(super) fn metadata(&mut self, artifact: &Artifact) -> Result<(), Problem> {
        // A full query walks the verified page and shard lists once per
        // cursor. Each artifact still has its own size and digest checks.
        if self.full {
            return Ok(());
        }
        self.metadata = self
            .metadata
            .checked_sub(artifact.bytes)
            .ok_or(Problem::Budget)?;
        self.metadata_objects = self
            .metadata_objects
            .checked_sub(1)
            .ok_or(Problem::Budget)?;
        Ok(())
    }

    pub(super) fn group(&mut self, fields: usize) -> Result<(), Problem> {
        if self.full {
            self.bytes = crate::iceberg::scan_plan::FULL_GROUP_BYTES as u64;
            return Ok(());
        }
        self.groups = self.groups.checked_sub(1).ok_or(Problem::Budget)?;
        self.ranges = self.ranges.checked_sub(fields).ok_or(Problem::Budget)?;
        Ok(())
    }
}

struct Projection {
    selected: Vec<usize>,
    read: Vec<usize>,
    predicate: Vec<parquet::FieldFilter>,
    equality: Option<usize>,
}

impl Projection {
    fn query(
        root: &Root,
        columns: Option<&str>,
        selection: rows::Selection,
    ) -> Result<Self, Problem> {
        let schema = &root.schema;
        let selected: Vec<usize> = match columns {
            Some(columns) if !columns.is_empty() && columns.len() <= 1024 => columns
                .split(',')
                .map(|value| {
                    let id = value
                        .parse::<u32>()
                        .map_err(|_| input("Pass comma-separated dataset field IDs"))?;
                    schema
                        .fields
                        .iter()
                        .position(|field| field.id == id)
                        .ok_or_else(|| input("Projection contains an unknown dataset field ID"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(input("Pass comma-separated dataset field IDs")),
            None => (0..schema.fields.len()).collect(),
        };
        if selected.iter().collect::<HashSet<_>>().len() != selected.len() {
            return Err(input("Projection contains duplicate dataset field IDs"));
        }
        let equality = schema
            .fields
            .iter()
            .position(|f| Some(f.id) == schema.equality);
        let mut read = selected.clone();
        let tests = match selection {
            rows::Selection::Rows => Vec::new(),
            rows::Selection::Filter {
                predicates,
                sort: None,
            } => predicates,
            _ => return Err(Problem::Capability),
        };
        let mut predicate = Vec::new();
        for p in tests {
            let field = schema
                .fields
                .iter()
                .position(|f| {
                    f.name == p.column
                        && (Some(f.id) == schema.equality || schema.profile.contains(&f.id))
                })
                .ok_or(Problem::Capability)?;
            let value = if matches!(schema.fields[field].kind, inventory::Logical::Int64)
                && !p.value.is_null()
            {
                let number = p
                    .value
                    .as_i64()
                    .or_else(|| p.value.as_str()?.parse().ok())
                    .ok_or_else(|| input("The indexed field requires a signed 64-bit integer"))?;
                Value::from(number)
            } else {
                p.value
            };
            if !read.contains(&field) {
                read.push(field);
            }
            predicate.push(parquet::FieldFilter {
                field,
                op: p.op,
                value,
            });
        }
        Ok(Self {
            selected,
            read,
            predicate,
            equality,
        })
    }

    fn accepts(&self, bounds: Option<Bounds>) -> bool {
        self.predicate.iter().all(|test| {
            if Some(test.field) != self.equality {
                return true;
            }
            test.value
                .as_i64()
                .is_none_or(|n| bounds.is_some_and(|b| b.includes(test.op, n)))
        })
    }

    fn digest(
        &self,
        repo: &Repository,
        key: &index::Key,
        artifact: &Artifact,
    ) -> Result<[u8; 32], Error> {
        let parts = (&key.config, &key.split, &self.selected, &self.predicate);
        let mut hash = blake3::Hasher::new();
        hash.update(repo.id.as_bytes());
        hash.update(&repo.ownership_epoch.to_be_bytes());
        hash.update(key.commit.as_bytes());
        hash.update(&artifact.digest);
        hash.update(&serde_json::to_vec(&parts)?);
        Ok(*hash.finalize().as_bytes())
    }
}

fn cursor_clock() -> Result<u64, Problem> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| input("Dataset cursor clock is unavailable"))
}

fn cursor_signature(key: &[u8; 32], bytes: &[u8]) -> blake3::Hash {
    let mut signature = blake3::Hasher::new_keyed(key);
    signature.update(b"crab.dataset.parquet-cursor.v1\0");
    signature.update(bytes);
    signature.finalize()
}

fn cursor_offset(key: &[u8; 32], query: [u8; 32], token: &str) -> Result<u64, Problem> {
    let invalid = || input("Invalid dataset continuation");
    if token.len() > 768 {
        return Err(invalid());
    }
    let (payload, signature) = token.split_once('.').ok_or_else(invalid)?;
    let payload = decode_hex(payload)?;
    let signature = blake3::Hash::from_hex(signature).map_err(|_| invalid())?;
    if signature != cursor_signature(key, &payload) {
        return Err(invalid());
    }
    let cursor: Cursor = serde_json::from_slice(&payload).map_err(|_| invalid())?;
    if cursor.expires <= cursor_clock()? || cursor.query != query {
        return Err(invalid());
    }
    Ok(cursor.offset)
}

fn cursor_token(key: &[u8; 32], query: [u8; 32], offset: u64) -> Result<String, Problem> {
    let cursor = Cursor {
        query,
        offset,
        expires: cursor_clock()?.saturating_add(CURSOR_TTL),
    };
    let bytes = serde_json::to_vec(&cursor).map_err(Error::from)?;
    Ok(format!(
        "{}.{}",
        representation::encode_hex(&bytes),
        cursor_signature(key, &bytes)
    ))
}

pub(in crate::api::datasets) async fn viewer(
    reader: &source::Reader<'_>,
    key: &index::Key,
    artifact: &Artifact,
    total: u64,
    window: hub::Window,
) -> Result<hub::Page, Problem> {
    use arrow_schema::{DataType, Field};
    let query = Query {
        offset: Some(window.offset),
        length: window.length,
        columns: None,
        cursor: None,
    };
    let (page, root) = read_page(reader, key, artifact, rows::Selection::Rows, query).await?;
    let rows::Page::Ready { mut rows, .. } = page else {
        return Err(Error::Invalid.into());
    };
    if root.rows != total {
        return Err(Error::Invalid.into());
    }
    // Inventory fields can rename or omit physical columns. Expose the same
    // logical schema the projection used, including nullable missing fields.
    let fields = root
        .schema
        .fields
        .into_iter()
        .map(|field| {
            let kind = match field.kind {
                inventory::Logical::Int64 => DataType::Int64,
                inventory::Logical::Utf8 => DataType::Utf8,
                inventory::Logical::Float64 => DataType::Float64,
                inventory::Logical::Boolean => DataType::Boolean,
            };
            Field::new(field.name, kind, field.nullable)
        })
        .collect::<Vec<_>>();
    // Browser rows use decimal strings to protect JS precision. Viewer
    // clients expect the advertised integer, including IDs beyond 2^53.
    for field in fields.iter().filter(|f| f.data_type() == &DataType::Int64) {
        for row in &mut rows {
            let cell = row.row.get_mut(field.name()).ok_or(Error::Invalid)?;
            if !cell.is_null() {
                *cell = Value::from(
                    cell.as_str()
                        .and_then(|v| v.parse::<i64>().ok())
                        .ok_or(Error::Invalid)?,
                );
            }
        }
    }
    Ok(hub::Page {
        rows,
        total,
        schema: Arc::new(arrow_schema::Schema::new(fields)),
    })
}

pub(in crate::api::datasets) async fn read(
    reader: &source::Reader<'_>,
    key: &index::Key,
    artifact: &Artifact,
    selection: rows::Selection,
    query: Query,
) -> Result<rows::Page, Problem> {
    Ok(read_page(reader, key, artifact, selection, query).await?.0)
}

async fn read_page(
    reader: &source::Reader<'_>,
    key: &index::Key,
    artifact: &Artifact,
    selection: rows::Selection,
    query: Query,
) -> Result<(rows::Page, Root), Problem> {
    let source::Reader { server, repo, .. } = *reader;
    let cache = &server.dataset_indexes.sharded;
    let index_timing = Phase::Index.start(reader.timing);
    let mut budget = ReadBudget::default();
    budget.metadata(artifact)?;
    let root: Root = cache.json(repo, artifact, ROOT_BYTES).await?;
    root.schema.validate()?;
    check_pages(&root)?;
    let projection = Projection::query(&root, query.columns.as_deref(), selection)?;
    let digest = projection.digest(repo, key, artifact)?;
    let offset = match (query.cursor.as_deref(), query.offset) {
        (Some(cursor), None) => cursor_offset(&server.cursor_key, digest, cursor)?,
        (None, offset) => offset.unwrap_or(0),
        _ => return Err(input("Pass a dataset offset or continuation")),
    };
    drop(index_timing);
    let mut result = PageResult {
        rows: Vec::new(),
        next: None,
        scanned: offset,
        bytes: RESPONSE_BYTES,
    };
    let scan = read_pages(
        reader,
        &root,
        &projection,
        offset,
        query.length,
        &mut result,
        &mut budget,
    )
    .await;
    match scan {
        // A sparse filter may consume the scan budget before its next hit.
        // Resume only at a proven boundary, never skip an oversized first group.
        Err(Problem::Budget) if result.scanned > offset && result.scanned < root.rows => {
            result.next = Some(result.scanned);
        }
        other => other?,
    }
    let cursor = result
        .next
        .map(|offset| cursor_token(&server.cursor_key, digest, offset))
        .transpose()?;
    Ok((
        rows::Page::Ready {
            rows: result.rows,
            next_offset: result.next,
            next_cursor: Some(cursor),
        },
        root,
    ))
}

pub(super) fn check_pages(root: &Root) -> Result<(), Error> {
    if root.pages.is_empty() || root.pages.len() > inventory::MAX_PAGES {
        return Err(Error::Invalid);
    }
    let mut end = 0;
    for page in &root.pages {
        if page.start != end || page.end <= end {
            return Err(Error::Invalid);
        }
        end = page.end;
    }
    if end != root.rows {
        return Err(Error::Invalid);
    }
    Ok(())
}

struct PageResult {
    rows: Vec<rows::Row>,
    next: Option<u64>,
    scanned: u64,
    bytes: usize,
}

pub(super) async fn open_page(
    cache: &Cache,
    repo: &Repository,
    page: &Page,
    budget: &mut ReadBudget,
) -> Result<Vec<Shard>, Problem> {
    budget.metadata(&page.artifact)?;
    let shards = cache
        .json::<ShardPage>(repo, &page.artifact, PAGE_BYTES)
        .await?
        .shards;
    let mut end = page.start;
    if shards.is_empty() || shards.len() > inventory::MAX_SHARDS_PER_PAGE {
        return Err(Error::Invalid.into());
    }
    for shard in &shards {
        if shard.start != end || shard.end <= end {
            return Err(Error::Invalid.into());
        }
        end = shard.end;
    }
    if end != page.end {
        return Err(Error::Invalid.into());
    }
    Ok(shards)
}

async fn read_pages(
    reader: &source::Reader<'_>,
    root: &Root,
    projection: &Projection,
    offset: u64,
    length: usize,
    result: &mut PageResult,
    budget: &mut ReadBudget,
) -> Result<(), Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let first_page = root.pages.partition_point(|page| page.end <= offset);
    for page in &root.pages[first_page..] {
        result.scanned = offset.max(page.start);
        if !projection.accepts(page.bounds) {
            continue;
        }
        let index_timing = Phase::Index.start(reader.timing);
        let shards = open_page(cache, reader.repo, page, budget).await?;
        drop(index_timing);
        let first_shard = shards.partition_point(|shard| shard.end <= offset);
        for shard in &shards[first_shard..] {
            result.scanned = offset.max(shard.start);
            if !projection.accepts(shard.bounds)
                || shard.stats.as_ref().is_some_and(|stats| {
                    projection
                        .predicate
                        .iter()
                        .any(|p| !stats.possible(&root.schema.fields[p.field].name, p.op, &p.value))
                })
            {
                continue;
            }
            load_shard(
                reader,
                &root.schema,
                shard,
                projection,
                offset,
                length,
                result,
                budget,
            )
            .await?;
            if result.next.is_some() {
                return Ok(());
            }
            if projection.predicate.is_empty()
                && result.rows.len() == length
                && shard.end < root.rows
            {
                result.next = Some(shard.end);
                return Ok(());
            }
        }
    }
    Ok(())
}

pub(super) struct Opened {
    pub(super) verified: VerifiedShard,
    pub(super) source: source::Source,
    pub(super) footer: parquet::Footer,
    pub(super) bytes: Bytes,
}

pub(super) async fn open_shard(
    reader: &source::Reader<'_>,
    schema: &Schema,
    shard: &Shard,
    budget: &mut ReadBudget,
) -> Result<Opened, Problem> {
    let cache = &reader.server.dataset_indexes.sharded;

    budget.metadata(&shard.artifact)?;
    let verified: VerifiedShard = cache
        .json(reader.repo, &shard.artifact, SHARD_BYTES)
        .await?;
    budget.metadata(&verified.footer)?;
    let bytes = cache
        .read(reader.repo, &verified.footer, parquet::MAX_FOOTER)
        .await?;
    let source = source::Source::resolve(reader.data, &shard.path).await?;
    let mut hash = shard_identity(schema)?;
    hash.update(source.metadata.oid.as_bytes());
    let count = verified.validate(hash.finalize(), source.size)?;
    if count != shard.end - shard.start {
        return Err(Error::Invalid.into());
    }
    let footer = parquet::Footer::parse(&bytes, source.size, schema)?;
    if footer.groups().len() != verified.groups.len() {
        return Err(Error::Invalid.into());
    }
    Ok(Opened {
        verified,
        source,
        footer,
        bytes,
    })
}

async fn load_shard(
    reader: &source::Reader<'_>,
    schema: &Schema,
    shard: &Shard,
    projection: &Projection,
    offset: u64,
    length: usize,
    result: &mut PageResult,
    budget: &mut ReadBudget,
) -> Result<(), Problem> {
    let index_timing = Phase::Index.start(reader.timing);
    let Opened {
        verified,
        mut source,
        footer,
        ..
    } = open_shard(reader, schema, shard, budget).await?;
    drop(index_timing);

    let start = offset.saturating_sub(shard.start);
    let first_group = verified.groups.partition_point(|group| group.end <= start);
    let mut end = if first_group == 0 {
        0
    } else {
        verified.groups[first_group - 1].end
    };
    for (index, group) in verified.groups.iter().enumerate().skip(first_group) {
        let base = shard.start + end;
        if group.end - end != footer.groups()[index].num_rows() as u64 {
            return Err(Error::Invalid.into());
        }
        end = group.end;
        result.scanned = offset.max(base);
        if !projection.accepts(group.bounds) {
            continue;
        }
        budget.group(projection.read.len())?;
        let loaded = footer
            .read(
                reader,
                &mut source,
                index,
                &projection.read,
                &mut budget.bytes,
            )
            .await?;
        let query = GroupQuery {
            offset,
            base,
            predicate: projection.predicate.clone(),
            project: projection.selected.clone(),
            length: length - result.rows.len(),
            bytes: result.bytes,
            full_response: result.bytes == RESPONSE_BYTES,
        };
        let schema = schema.clone();
        let cancel_decode = reader.cancel.clone();
        let page = Phase::Decode
            .measure(reader.timing, async {
                tokio::task::spawn_blocking(move || loaded.page(query, &schema, &cancel_decode))
                    .await
            })
            .await
            .map_err(Error::from)??;
        result.bytes -= page.bytes;
        result.rows.extend(page.rows);
        if let Some(next) = page.next {
            result.next = Some(next);
            return Ok(());
        }
        if projection.predicate.is_empty()
            && result.rows.len() == length
            && shard.start + end < shard.end
        {
            result.next = Some(shard.start + end);
            return Ok(());
        }
    }
    Ok(())
}
