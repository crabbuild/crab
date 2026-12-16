use super::*;
use arrow_json::writer::{JsonArray, WriterBuilder};
use arrow_schema::DataType;
use parquet::arrow::{ProjectionMask, arrow_reader::RowSelection};
use rows::{Operator, Predicate, Row, Selection};

const MAX_PAGE_BYTES: usize = (4 << 20) - 1024;
const SCAN_BYTES: u64 = 32 << 20;
const SCAN_BLOCKS: usize = 16;

fn possible(block: &Block, selection: &Selection) -> bool {
    if !block.hints.possible(selection) {
        return false;
    }
    let Selection::Filter { predicates, .. } = selection else {
        return true;
    };
    predicates
        .iter()
        .all(|p| match (block.bounds.get(&p.column), p.value.as_i64()) {
            (Some(&(lo, hi)), Some(n)) => p.op.intersects(lo, hi, n),
            _ => true,
        })
}

fn root_field(column: &str, field: &str) -> bool {
    column == field
        || column
            .strip_prefix('/')
            .and_then(|path| path.split('/').next())
            .is_some_and(|root| root.replace("~1", "/").replace("~0", "~") == field)
}

fn contains(value: &Value, term: &str) -> bool {
    match value {
        Value::String(v) => v.to_lowercase().contains(term),
        Value::Object(map) => map.values().any(|v| contains(v, term)),
        Value::Array(list) => list.iter().any(|v| contains(v, term)),
        _ => false,
    }
}

fn matches_row(row: &Value, selection: &Selection) -> bool {
    match selection {
        Selection::Rows => true,
        Selection::Search { term, column } => column.as_ref().map_or_else(
            || contains(row, term),
            |name| {
                row.get(name)
                    .or_else(|| row.pointer(name))
                    .is_some_and(|v| contains(v, term))
            },
        ),
        Selection::Filter { predicates, .. } => {
            predicates.iter().all(|Predicate { column, op, value }| {
                row.get(column)
                    .or_else(|| row.pointer(column))
                    .is_some_and(|actual| op.matches(actual, value))
            })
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
                        column
                            .as_ref()
                            .is_none_or(|name| root_field(name, field.name()))
                            && matches!(
                                field.data_type(),
                                DataType::Timestamp(..)
                                    | DataType::Date32
                                    | DataType::Date64
                                    | DataType::Utf8
                                    | DataType::LargeUtf8
                                    | DataType::Struct(_)
                                    | DataType::List(_)
                                    | DataType::LargeList(_)
                                    | DataType::FixedSizeList(..)
                            )
                    }
                    Selection::Filter { predicates, .. } => predicates
                        .iter()
                        .any(|p| root_field(&p.column, field.name())),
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
            if let Selection::Filter { predicates, .. } = &self.selection
                && let [Predicate { op, value, .. }] = predicates.as_slice()
                && batch.num_columns() == 1
                && !predicates[0].column.starts_with('/')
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
    artifact: &Artifact,
    selection: Selection,
    query: sharded::Query,
) -> Result<rows::Page, Problem> {
    if query.cursor.is_some()
        || query.columns.is_some()
        || matches!(selection, Selection::Filter { sort: Some(_), .. })
    {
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
    Ok(rows::Page::Ready {
        rows: scan.rows,
        next_offset: next,
        next_cursor: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api::datasets) struct Sql {
    rev: String,
    config: String,
    split: String,
    query: String,
    scan: Option<ScanMode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ScanMode {
    Full,
}

// Accept only reductions that can be answered exactly by a verified summary.
// Every other SELECT requires a bounded scan in the isolated worker.
fn aggregate(stats: &Stats, sql: &str) -> Result<Value, Problem> {
    if sql.len() > 2048 {
        return Err(input("Query too long"));
    }
    static SYNTAX: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"(?ix-u)^\s*select\s+(?:(?P<key>[a-z_]\w*)\s*,\s*)?",
                r"(?P<func>count|sum|min|max)\s*\(\s*(?P<arg>\*|[a-z_]\w*)\s*\)",
                r"(?:\s+as\s+(?P<alias>[a-z_]\w*))?\s+from\s+data",
                r"(?:\s+where\s+(?P<field>[a-z_]\w*)\s*(?P<op><>|!=|<=|>=|=|<|>)\s*(?P<n>-?\d+))?",
                r"(?:\s+group\s+by\s+(?P<group>[a-z_]\w*)",
                r"(?:\s+order\s+by\s+(?P<order>[a-z_]\w*)(?:\s+asc)?)?)?\s*;?\s*$"
            ))
        });
    let parts = SYNTAX
        .as_ref()
        .map_err(|_| Error::Invalid)?
        .captures(sql)
        .ok_or(Problem::Capability)?;
    let capture = |name: &str| parts.name(name).map(|m| m.as_str());
    let function = parts["func"].to_ascii_lowercase();
    let alias = capture("alias").unwrap_or(&function);
    let key = capture("key");
    let arg = capture("arg").filter(|arg| *arg != "*");
    let filter = capture("field");
    let same_key = |name: &str| key.is_some_and(|key| key.eq_ignore_ascii_case(name));
    if key.is_some() != capture("group").is_some()
        || capture("group").is_some_and(|group| !same_key(group))
        || capture("order").is_some_and(|order| !same_key(order))
        || key.is_some_and(|name| name.eq_ignore_ascii_case(alias) || arg.is_some())
        || function != "count" && arg.is_none()
    {
        return Err(Problem::Capability);
    }
    let Some(name) = key.or(arg).or(filter) else {
        return Ok(json!([{(alias): stats.rows}]));
    };
    // Independent histograms cannot answer predicates across two columns.
    if filter.is_some_and(|field| field != name) {
        return Err(Problem::Capability);
    }
    let field = stats.fields.get(name).ok_or(Problem::Capability)?;
    let counts = field.counts.as_ref().ok_or(Problem::Capability)?;
    let predicate = if let Some(comparison) = capture("op") {
        let op = match comparison {
            "=" => Operator::Eq,
            "!=" | "<>" => Operator::Ne,
            "<" => Operator::Lt,
            "<=" => Operator::Le,
            ">" => Operator::Gt,
            ">=" => Operator::Ge,
            _ => return Err(Problem::Capability),
        };
        Some((
            op,
            parts["n"].parse::<i64>().map_err(|_| Problem::Capability)?,
        ))
    } else {
        None
    };
    let mut bins = counts.iter().copied().enumerate().filter(|&(value, n)| {
        n != 0 && predicate.is_none_or(|(op, x)| op.intersects(value as i64, value as i64, x))
    });
    if key.is_some() {
        let mut rows: Vec<_> = bins.map(|(i, n)| json!({(name):i,(alias):n})).collect();
        let nulls = field.nulls + field.absent(stats.rows);
        if nulls > 0 && predicate.is_none() {
            rows.push(json!({(name):null,(alias):nulls}));
        }
        return Ok(Value::Array(rows));
    }
    let value = match function.as_str() {
        "count" => json!(bins.map(|(_, n)| n).sum::<u64>()),
        "min" => json!(bins.next().map(|(i, _)| i)),
        "max" => json!(bins.next_back().map(|(i, _)| i)),
        "sum" => {
            let mut sum = None::<u64>;
            for (i, n) in bins {
                let term = (i as u64).checked_mul(n).ok_or(Error::Invalid)?;
                sum = Some(
                    sum.unwrap_or_default()
                        .checked_add(term)
                        .ok_or(Error::Invalid)?,
                );
            }
            json!(sum)
        }
        _ => return Err(Problem::Capability),
    };
    Ok(json!([{(alias):value}]))
}

async fn sql_rows(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    key: &Key,
    query: &str,
    data: (&Dataset, bool),
    cancel: &CancellationToken,
) -> Result<Response, Problem> {
    app::membership(server, principal, repo).await?;
    let (stats, rows) = match observe(server, repo, key).await? {
        Some(Status::Complete(Receipt::Columnar { root, rows })) => {
            let stats = load(server, repo, &root).await?.stats;
            if stats.rows != rows {
                return Err(Error::Invalid.into());
            }
            let result = aggregate(&stats, query)?;
            (stats, result)
        }
        Some(Status::Complete(Receipt::Sharded { root, rows, .. })) => {
            let stats =
                sharded::summary(&server.dataset_indexes.sharded, repo, &root, rows).await?;
            let result = match aggregate(&stats, query) {
                Err(Problem::Capability) => {
                    let (data, full) = data;
                    let _request = server
                        .dataset_requests
                        .try_acquire()
                        .map_err(|_| Problem::Busy)?;
                    let timing = crate::api::dataset_timing::ReadTiming::default();
                    let page = rows::PageAdmission::new(&timing);
                    page.acquire(server).await?;
                    let reader = sharded::Reader::new(
                        server,
                        principal,
                        repo,
                        data,
                        cancel,
                        &server.dataset_indexes.projections,
                        Some(&page),
                    );
                    sharded::sql::execute(&reader, &root, query, full).await?
                }
                result => result?,
            };
            (stats, result)
        }
        Some(Status::Complete(Receipt::Failed { message })) => return Ok(failed(message)),
        Some(Status::Complete(_)) => return Err(Problem::Capability),
        state => return Ok(pending(state)),
    };
    Ok::<_, Problem>(no_store(Json(
        json!({"commit":key.commit.to_string(),"config":key.config,"split":key.split,"source_rows":stats.rows,"rows":rows}),
    )))
}

pub(in crate::api::datasets) async fn sql(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Sql>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let full = params.scan.is_some();
    let deadline = if full {
        Duration::from_secs(300)
    } else {
        DEADLINE
    };
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let read = async {
        let (key, data) = resolve_open(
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
        let result = sql_rows(
            &server,
            &principal,
            &repo,
            &key,
            &params.query,
            (&data, full),
            &cancel,
        )
        .await;
        data.operation.finish(Ok(())).await?;
        let response = result?;
        app::membership(&server, &principal, &repo).await?;
        Ok::<_, Problem>(response)
    };
    let result = tokio::time::timeout(deadline, read)
        .await
        .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(result, admission))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::Int64Array;

    #[test]
    fn filtered_aggregates_require_one_complete_histogram_and_ignore_nulls() {
        let mut stats = Stats::default();
        let batch = RecordBatch::try_from_iter([
            (
                "id",
                Arc::new(Int64Array::from(vec![Some(0), None, Some(3)])) as arrow_array::ArrayRef,
            ),
            (
                "other",
                Arc::new(Int64Array::from(vec![1, 2, 3])) as arrow_array::ArrayRef,
            ),
        ])
        .unwrap();
        stats.observe(&batch).unwrap();
        for (query, expected) in [
            ("SELECT count(id) FROM data", json!([{"count":2}])),
            ("SELECT sum(id) FROM data WHERE id = 0", json!([{"sum":0}])),
            (
                "SELECT sum(id) FROM data WHERE id > 9",
                json!([{"sum":null}]),
            ),
            (
                "SELECT id,count(*) FROM data WHERE id <> 0 GROUP BY id",
                json!([{"id":3,"count":1}]),
            ),
        ] {
            assert_eq!(aggregate(&stats, query).unwrap(), expected);
        }
        for query in [
            "SELECT sum(id) FROM data WHERE other > 0",
            "SELECT max(*) FROM data",
            "SELECT count(*) FROM data WHERE id > 9223372036854775808",
            "SELECT count(*) FROM data; SELECT count(*) FROM data",
        ] {
            assert!(matches!(aggregate(&stats, query), Err(Problem::Capability)));
        }
    }
}
