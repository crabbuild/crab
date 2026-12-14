use super::*;
use arrow_json::writer::{JsonArray, WriterBuilder};
use arrow_schema::DataType;
use parquet::arrow::{ProjectionMask, arrow_reader::RowSelection};
use rows::{Operator, Row, Selection};

const MAX_PAGE_BYTES: usize = (4 << 20) - 1024;
const SCAN_BYTES: u64 = 32 << 20;
const SCAN_BLOCKS: usize = 16;

fn possible(block: &Block, selection: &Selection) -> bool {
    let Selection::Filter { column, op, value } = selection else {
        return true;
    };
    let (Some(&(lo, hi)), Some(n)) = (block.bounds.get(column), value.as_i64()) else {
        return true;
    };
    match op {
        Operator::Eq => lo <= n && n <= hi,
        Operator::Ne => lo != n || hi != n,
        Operator::Lt => lo < n,
        Operator::Le => lo <= n,
        Operator::Ge => hi >= n,
        Operator::Gt => hi > n,
    }
}

fn matches_row(row: &Value, selection: &Selection) -> bool {
    match selection {
        Selection::Rows => true,
        Selection::Search { term, column } => row.as_object().is_some_and(|fields| {
            fields.iter().any(|(name, v)| {
                column.as_ref().is_none_or(|c| c == name)
                    && v.as_str().is_some_and(|s| s.to_lowercase().contains(term))
            })
        }),
        Selection::Filter { column, op, value } => {
            let (Some((kind, key)), Some((target, needle))) =
                (row.get(column).and_then(db::scalar), db::scalar(value))
            else {
                return false;
            };
            kind == target
                && match op {
                    Operator::Eq => key == needle,
                    Operator::Ne => key != needle,
                    Operator::Lt => key < needle,
                    Operator::Le => key <= needle,
                    Operator::Gt => key > needle,
                    Operator::Ge => key >= needle,
                }
        }
    }
}

struct Scan {
    selection: Selection,
    offset: u64,
    length: usize,
    bytes: usize,
    rows: Vec<Row>,
}

fn json_rows(batch: &RecordBatch) -> Result<Vec<Value>, Error> {
    let mut buf = Vec::new();
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(&mut buf);
    writer.write(batch)?;
    writer.finish()?;
    drop(writer);
    Ok(serde_json::from_slice(&buf)?)
}

impl Scan {
    // Apply the predicate to its own columns first. Only materialize wide
    // rows for the small set of matching ordinals that can fit this page.
    fn ordinals(
        &self,
        reader: Reader<Bytes>,
        offset: usize,
        count: usize,
        cancel: &CancellationToken,
    ) -> Result<Vec<usize>, Error> {
        let limit = self.length - self.rows.len();
        if matches!(self.selection, Selection::Rows) {
            return Ok((offset..count).take(limit).collect());
        }
        let fields: Vec<_> = reader
            .schema()
            .fields()
            .iter()
            .enumerate()
            .filter_map(|(i, field)| {
                let keep = match &self.selection {
                    Selection::Search { column, .. } => {
                        column.as_ref().is_none_or(|name| name == field.name())
                            && matches!(
                                field.data_type(),
                                DataType::Timestamp(..)
                                    | DataType::Date32
                                    | DataType::Date64
                                    | DataType::Utf8
                                    | DataType::LargeUtf8
                            )
                    }
                    Selection::Filter { column, .. } => column == field.name(),
                    Selection::Rows => true,
                };
                keep.then_some(i)
            })
            .collect();
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let mask = ProjectionMask::roots(reader.parquet_schema(), fields);
        let mut result = Vec::with_capacity(limit);
        let mut current = offset;
        for batch in reader
            .with_projection(mask)
            .with_offset(offset)
            .with_batch_size(512)
            .build()?
        {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let batch = batch?;
            if let Selection::Filter { op, value, .. } = &self.selection
                && let Some(target) = value.as_i64()
                && let Some(values) = batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<arrow_array::Int64Array>()
            {
                for n in values.iter() {
                    if n.is_some_and(|n| match op {
                        Operator::Eq => n == target,
                        Operator::Ne => n != target,
                        Operator::Lt => n < target,
                        Operator::Le => n <= target,
                        Operator::Gt => n > target,
                        Operator::Ge => n >= target,
                    }) {
                        result.push(current);
                    }
                    current += 1;
                    if result.len() == limit {
                        return Ok(result);
                    }
                }
                continue;
            }
            for row in json_rows(&batch)? {
                if matches_row(&row, &self.selection) {
                    result.push(current);
                }
                current += 1;
                if result.len() == limit {
                    return Ok(result);
                }
            }
        }
        if current != count {
            return Err(Error::Invalid);
        }
        Ok(result)
    }

    fn decode(
        mut self,
        body: Bytes,
        start: u64,
        end: u64,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        let reader = Reader::try_new(body.clone())?;
        let count = (end - start) as usize;
        if reader.metadata().file_metadata().num_rows() != count as i64 || count > BLOCK_ROWS {
            return Err(Error::Invalid);
        }
        let offset = (self.offset - start) as usize;
        let ordinals = self.ordinals(reader, offset, count, cancel)?;
        if !ordinals.is_empty() {
            let pick =
                RowSelection::from_consecutive_ranges(ordinals.iter().map(|&i| i..i + 1), count);
            let reader = Reader::try_new(body)?
                .with_row_selection(pick)
                .with_batch_size(32)
                .build()?;
            let mut positions = ordinals.into_iter();
            for batch in reader {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                for row in json_rows(&batch?)? {
                    let row_idx = start + positions.next().ok_or(Error::Invalid)? as u64;
                    let size = serde_json::to_vec(&row)?.len() + 64;
                    if size > MAX_PAGE_BYTES {
                        return Err(Error::Input("Row exceeds the page size limit"));
                    }
                    if self.bytes + size > MAX_PAGE_BYTES {
                        self.offset = row_idx;
                        return Ok(self);
                    }
                    self.bytes += size;
                    self.rows.push(Row { row_idx, row });
                    if self.rows.len() == self.length {
                        self.offset = row_idx + 1;
                        return Ok(self);
                    }
                }
            }
            if positions.next().is_some() {
                return Err(Error::Invalid);
            }
        }
        self.offset = end;
        Ok(self)
    }
}

pub(in crate::api::datasets::index) async fn page(
    reader: &sharded::Reader<'_>,
    key: &Key,
    artifact: &Artifact,
    selection: Selection,
    query: sharded::Query,
) -> Result<Response, Problem> {
    if query.cursor.is_some() || query.columns.is_some() {
        return Err(Problem::Capability);
    }
    let root = load(reader.server, reader.repo, artifact).await?;
    let cache = &reader.server.dataset_indexes.sharded;
    let mut scan = Scan {
        selection,
        offset: query.offset.unwrap_or(0),
        length: query.length,
        bytes: 0,
        rows: Vec::new(),
    };
    let mut bytes = 0;
    let mut reads = 0;
    let first = root.files.partition_point(|f| f.end <= scan.offset);
    'files: for (i, entry) in root.files.iter().enumerate().skip(first).take(8) {
        let base = if i == 0 { 0 } else { root.files[i - 1].end };
        let file: FileIndex = cache
            .json(reader.repo, &entry.artifact, PROFILE_BYTES)
            .await?;
        if base.checked_add(file.stats.rows) != Some(entry.end) {
            return Err(Error::Invalid.into());
        }
        let first = file.blocks.partition_point(|b| b.end <= scan.offset - base);
        for (j, block) in file.blocks.iter().enumerate().skip(first) {
            let start = base + if j == 0 { 0 } else { file.blocks[j - 1].end };
            let end = base
                .checked_add(block.end)
                .filter(|&n| n > scan.offset && n <= entry.end && start <= scan.offset)
                .ok_or(Error::Invalid)?;
            if !possible(block, &scan.selection) {
                scan.offset = end;
                continue;
            }
            if reads >= SCAN_BLOCKS || bytes + block.data.bytes > SCAN_BYTES {
                break 'files;
            }
            let body = cache.read(reader.repo, &block.data, BLOCK_BYTES).await?;
            reads += 1;
            bytes += block.data.bytes;
            let cancel = reader.cancel.clone();
            scan = tokio::task::spawn_blocking(move || scan.decode(body, start, end, &cancel))
                .await
                .map_err(Error::from)??;
            if scan.offset < end || scan.rows.len() == scan.length {
                break 'files;
            }
        }
        if scan.offset != entry.end {
            return Err(Error::Invalid.into());
        }
    }
    let next = (scan.offset < root.stats.rows).then_some(scan.offset);
    reader
        .server
        .metrics
        .datasets()
        .blocks
        .increment(reads as u64);
    reader
        .server
        .metrics
        .datasets()
        .block_bytes
        .increment(bytes);
    Ok(no_store(Json(
        json!({"commit":key.commit.to_string(),"split":key.split,"config":key.config,"rows":scan.rows,"next_offset":next}),
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api::datasets) struct Sql {
    rev: String,
    config: String,
    split: String,
    query: String,
}

// Accept only reductions that can be answered exactly by a verified summary.
// User input is never executed by a general SQL engine or passed to storage.
fn aggregate(stats: &Stats, sql: &str) -> Result<Value, Problem> {
    if sql.len() > 2048 {
        return Err(input("Query too long"));
    }
    let syntax=regex::Regex::new(r"(?i)^\s*select\s+(?:([a-z_][a-z_0-9]*)\s*,\s*)?count\s*\(\s*\*\s*\)(?:\s+as\s+([a-z_][a-z_0-9]*))?\s+from\s+data(?:\s+group\s+by\s+([a-z_][a-z_0-9]*)(?:\s+order\s+by\s+([a-z_][a-z_0-9]*)(?:\s+asc)?)?)?\s*;?\s*$").map_err(|_|Error::Invalid)?;
    let parts = syntax.captures(sql).ok_or(Problem::Capability)?;
    let alias = parts.get(2).map_or("count", |m| m.as_str());
    let Some(group) = parts.get(1) else {
        if parts.get(3).is_some() {
            return Err(Problem::Capability);
        }
        return Ok(json!([{(alias):stats.rows}]));
    };
    let name = group.as_str();
    if name.eq_ignore_ascii_case(alias)
        || !parts
            .get(3)
            .is_some_and(|m| m.as_str().eq_ignore_ascii_case(name))
        || parts
            .get(4)
            .is_some_and(|m| !m.as_str().eq_ignore_ascii_case(name))
    {
        return Err(Problem::Capability);
    }
    let field = stats.fields.get(name).ok_or(Problem::Capability)?;
    let counts = field.counts.as_ref().ok_or(Problem::Capability)?;
    let mut rows: Vec<_> = counts
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| json!({(name):i,(alias):n}))
        .collect();
    let nulls = field.nulls + field.absent(stats.rows);
    if nulls > 0 {
        rows.push(json!({(name):null,(alias):nulls}));
    }
    Ok(Value::Array(rows))
}

pub(in crate::api::datasets) async fn sql(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Sql>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let read = async {
        let key = resolve(
            &server,
            &repo,
            &Selector {
                rev: params.rev,
                config: params.config,
                split: params.split,
            },
            &cancel,
        )
        .await?;
        app::membership(&server, &principal, &repo).await?;
        let stats = match observe(&server, &repo, &key).await? {
            Some(Status::Complete(Receipt::Columnar { root, rows })) => {
                let stats = load(&server, &repo, &root).await?.stats;
                if stats.rows != rows {
                    return Err(Error::Invalid.into());
                }
                stats
            }
            Some(Status::Complete(Receipt::Sharded { root, rows, .. })) => {
                sharded::summary(&server.dataset_indexes.sharded, &repo, &root, rows).await?
            }
            Some(Status::Complete(Receipt::Failed { message })) => return Ok(failed(message)),
            Some(Status::Complete(_)) => return Err(Problem::Capability),
            state => return Ok(pending(state)),
        };
        let rows = aggregate(&stats, &params.query)?;
        app::membership(&server, &principal, &repo).await?;
        Ok::<_, Problem>(no_store(Json(
            json!({"commit":key.commit.to_string(),"config":key.config,"split":key.split,"source_rows":stats.rows,"rows":rows}),
        )))
    };
    let result = tokio::time::timeout(DEADLINE, read)
        .await
        .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(result, admission))
}
