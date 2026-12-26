use super::*;
use arrow_json::writer::{JsonArray, WriterBuilder};
use arrow_schema::DataType;
use parquet::arrow::{ProjectionMask, arrow_reader::RowSelection};
use rows::{Condition, Operator, Predicate, Row, Selection};

const MAX_PAGE_BYTES: usize = (4 << 20) - 1024;
const SCAN_BYTES: u64 = 32 << 20;
const SCAN_BLOCKS: usize = 16;
// File indexes a counting scan may read, the sharded interactive metadata
// object budget.
const SCAN_FILES: usize = 48;
// Sort keys a sorted `Where` window may hold, the scan's byte budget.
const SORT_BYTES: usize = SCAN_BYTES as usize;

fn possible(block: &Block, selection: &Selection) -> bool {
    if !block.hints.possible(selection) {
        return false;
    }
    match selection {
        Selection::Filter { predicates, .. } => {
            predicates
                .iter()
                .all(|p| match (block.bounds.get(&p.column), p.value.as_i64()) {
                    (Some(&(lo, hi)), Some(n)) => p.op.intersects(lo, hi, n),
                    _ => true,
                })
        }
        Selection::Where {
            condition: Some(condition),
            ..
        } => may(condition, &block.bounds, true),
        _ => true,
    }
}

/// Whether some row of a block with integer `bounds` may evaluate to
/// `want`. Bounds cover every non-null value, and a null makes a
/// comparison unknown, so a block outside them cannot match.
fn may(condition: &Condition, bounds: &BTreeMap<String, (i64, i64)>, want: bool) -> bool {
    match condition {
        Condition::And(a, b) if want => may(a, bounds, true) && may(b, bounds, true),
        Condition::Or(a, b) if !want => may(a, bounds, false) && may(b, bounds, false),
        Condition::And(a, b) | Condition::Or(a, b) => may(a, bounds, want) || may(b, bounds, want),
        Condition::Not(inner) => may(inner, bounds, !want),
        Condition::Compare { column, op, value } => {
            let op = if want { *op } else { op.negated() };
            match (bounds.get(column), value.as_i64()) {
                (Some(&(lo, hi)), Some(n)) => op.intersects(lo, hi, n),
                _ => true,
            }
        }
        Condition::In { column, values } if want => match bounds.get(column) {
            Some(&(lo, hi)) => values
                .iter()
                .any(|v| v.as_i64().is_none_or(|n| lo <= n && n <= hi)),
            None => true,
        },
        Condition::In { .. } | Condition::IsNull(_) | Condition::Like { .. } => true,
    }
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
        Selection::Where { condition, .. } => {
            condition.as_ref().is_none_or(|c| c.eval(row) == Some(true))
        }
    }
}

/// A row's `Where` sort keys, from `rows::cell`.
type Keys = Vec<Option<(i64, Vec<u8>)>>;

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
    // With `keys`, also records each match's `Where` sort keys.
    fn ordinals(
        &self,
        reader: Reader<Bytes>,
        (offset, count, limit): (usize, usize, usize),
        mut keys: Option<&mut Vec<Keys>>,
        cancel: &CancellationToken,
    ) -> Result<Vec<usize>, Error> {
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
                    Selection::Where { condition, order } => {
                        let mut columns: Vec<&str> =
                            order.iter().map(|s| s.column.as_str()).collect();
                        if let Some(condition) = condition {
                            condition.columns(&mut columns);
                        }
                        columns.contains(&field.name().as_str())
                    }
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
                    if let (Some(keys), Selection::Where { order, .. }) =
                        (keys.as_mut(), &self.selection)
                    {
                        keys.push(order.iter().map(|s| rows::cell(&row, &s.column)).collect());
                    }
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
        let limit = self.length - self.rows.len();
        let ordinals = self.ordinals(reader, (offset, count, limit), None, cancel)?;
        self.offset = self
            .materialize(body, start, count, ordinals, cancel)?
            .unwrap_or(end);
        Ok(self)
    }

    /// Like `decode`, but counts every match in the block and keeps only the
    /// matches at positions `[skip, skip + length)` of the whole Split, where
    /// `seen` matches precede this block. Returns the block's match count.
    fn tally(
        mut self,
        body: Bytes,
        (start, end): (u64, u64),
        (skip, seen): (u64, u64),
        cancel: &CancellationToken,
    ) -> Result<(Self, u64), Error> {
        let reader = Reader::try_new(body.clone())?;
        let count = (end - start) as usize;
        if reader.metadata().file_metadata().num_rows() != count as i64 || count > BLOCK_ROWS {
            return Err(Error::Invalid);
        }
        let hits = self.ordinals(reader, (0, count, usize::MAX), None, cancel)?;
        let matched = hits.len() as u64;
        let first = usize::try_from(skip.saturating_sub(seen)).unwrap_or(usize::MAX);
        let wanted = hits
            .into_iter()
            .skip(first)
            .take(self.length - self.rows.len())
            .collect();
        if self
            .materialize(body, start, count, wanted, cancel)?
            .is_some()
        {
            // Freeze a window the byte limit stopped, so later blocks cannot
            // append rows after the gap. The caller sees a short window.
            self.length = self.rows.len();
        }
        Ok((self, matched))
    }

    /// Appends the rows at `ordinals` of a block that starts at `start`.
    /// Returns the next source row when the page fills or its byte limit stops it.
    fn materialize(
        &mut self,
        body: Bytes,
        start: u64,
        count: usize,
        ordinals: Vec<usize>,
        cancel: &CancellationToken,
    ) -> Result<Option<u64>, Error> {
        if ordinals.is_empty() {
            return Ok(None);
        }
        let pick = RowSelection::from_consecutive_ranges(ordinals.iter().map(|&i| i..i + 1), count);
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
                    return Ok(Some(row_idx));
                }
                self.bytes += size;
                self.rows.push(Row { row_idx, row });
                if self.rows.len() == self.length {
                    return Ok(Some(row_idx + 1));
                }
            }
        }
        if positions.next().is_some() {
            return Err(Error::Invalid);
        }
        Ok(None)
    }

    /// Sorts every match of a `Where` across `blocks` of `(body, start, end)`
    /// and keeps matches `[skip, skip + length)`. Returns the match count, or
    /// `None` when the sort keys exceed `SORT_BYTES`.
    fn sorted(
        mut self,
        blocks: &[(Bytes, u64, u64)],
        skip: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<(Self, u64)>, Error> {
        let mut hits: Vec<(Keys, u64, usize)> = Vec::new();
        let mut bytes = 0usize;
        for (block, (body, start, end)) in blocks.iter().enumerate() {
            let reader = Reader::try_new(body.clone())?;
            let count = (end - start) as usize;
            if reader.metadata().file_metadata().num_rows() != count as i64 || count > BLOCK_ROWS {
                return Err(Error::Invalid);
            }
            let mut keys = Vec::new();
            let found = self.ordinals(reader, (0, count, usize::MAX), Some(&mut keys), cancel)?;
            if found.len() != keys.len() {
                return Err(Error::Invalid);
            }
            for (ordinal, keys) in found.into_iter().zip(keys) {
                bytes += 32
                    + keys
                        .iter()
                        .flatten()
                        .map(|(_, v)| v.len() + 32)
                        .sum::<usize>();
                if bytes > SORT_BYTES {
                    return Ok(None);
                }
                hits.push((keys, start + ordinal as u64, block));
            }
        }
        let Selection::Where { order, .. } = &self.selection else {
            return Err(Error::Invalid);
        };
        hits.sort_by(|a, b| rows::order(order, &a.0, &b.0).then(a.1.cmp(&b.1)));
        let total = hits.len() as u64;
        let first = usize::try_from(skip).unwrap_or(usize::MAX);
        let window: Vec<(u64, usize)> = hits
            .into_iter()
            .skip(first)
            .take(self.length)
            .map(|(_, row_idx, block)| (row_idx, block))
            .collect();
        let mut by_block: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &(row_idx, block) in &window {
            let start = blocks.get(block).ok_or(Error::Invalid)?.1;
            by_block
                .entry(block)
                .or_default()
                .push((row_idx - start) as usize);
        }
        self.length = window.len();
        for (block, mut ordinals) in by_block {
            let (body, start, end) = &blocks[block];
            ordinals.sort_unstable();
            let count = (end - start) as usize;
            if self
                .materialize(body.clone(), *start, count, ordinals, cancel)?
                .is_some()
            {
                break;
            }
        }
        // Rows arrive in block order. Keep the longest prefix of the sorted
        // window, so a page the byte limit stopped stays short, not gapped.
        let rank: BTreeMap<u64, usize> = window
            .iter()
            .enumerate()
            .map(|(rank, &(row_idx, _))| (row_idx, rank))
            .collect();
        self.rows
            .sort_by_key(|row| rank.get(&row.row_idx).copied().unwrap_or(usize::MAX));
        let prefix = self
            .rows
            .iter()
            .enumerate()
            .take_while(|(i, row)| rank.get(&row.row_idx) == Some(i))
            .count();
        self.rows.truncate(prefix);
        Ok(Some((self, total)))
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
        || matches!(&selection, Selection::Where { order, .. } if !order.is_empty())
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

/// Returns matches `[skip, skip + length)` of a search, an unsorted filter or
/// a `Where`, and the number of matches. Counting scans every block that
/// block bounds and hints cannot exclude, so a Split whose scan exceeds the
/// interactive read budget returns `Problem::Budget` instead of a partial
/// count. A sorted `Where` ranks all matches within the same budget.
pub(in crate::api::datasets::index) async fn window(
    reader: &sharded::Reader<'_>,
    artifact: &Artifact,
    selection: Selection,
    skip: u64,
    length: usize,
) -> Result<(Vec<Row>, u64), Problem> {
    if matches!(
        selection,
        Selection::Rows | Selection::Filter { sort: Some(_), .. }
    ) {
        return Err(Problem::Capability);
    }
    let sorting = matches!(&selection, Selection::Where { order, .. } if !order.is_empty());
    let root = load(reader.server, reader.repo, artifact).await?;
    if root.files.len() > SCAN_FILES {
        return Err(Problem::Budget);
    }
    // A sort ranks every match before the window, so it keeps the bodies of
    // the blocks it reads. The scan budget bounds them, and their keys stay
    // under `SORT_BYTES`.
    let mut kept = Vec::new();
    let cache = &reader.server.dataset_indexes.sharded;
    let mut scan = Scan {
        selection,
        offset: 0,
        length,
        bytes: 0,
        rows: Vec::new(),
    };
    let (mut total, mut reads, mut bytes) = (0u64, 0, 0);
    let mut base = 0u64;
    for entry in &root.files {
        let file: FileIndex = cache
            .json(reader.repo, &entry.artifact, PROFILE_BYTES)
            .await?;
        if base.checked_add(file.stats.rows) != Some(entry.end) {
            return Err(Error::Invalid.into());
        }
        let mut start = base;
        for block in &file.blocks {
            let end = base
                .checked_add(block.end)
                .filter(|&n| n > start && n <= entry.end)
                .ok_or(Error::Invalid)?;
            let range = (start, end);
            start = end;
            if !possible(block, &scan.selection) {
                continue;
            }
            if reads >= SCAN_BLOCKS || bytes + block.data.bytes > SCAN_BYTES {
                return Err(Problem::Budget);
            }
            let body = cache.read(reader.repo, &block.data, BLOCK_BYTES).await?;
            reads += 1;
            bytes += block.data.bytes;
            if sorting {
                kept.push((body, range.0, range.1));
                continue;
            }
            let cancel = reader.cancel.clone();
            let seen = total;
            let matched;
            (scan, matched) =
                tokio::task::spawn_blocking(move || scan.tally(body, range, (skip, seen), &cancel))
                    .await
                    .map_err(Error::from)??;
            total += matched;
        }
        if start != entry.end {
            return Err(Error::Invalid.into());
        }
        base = entry.end;
    }
    if base != root.stats.rows {
        return Err(Error::Invalid.into());
    }
    let metrics = reader.server.metrics.datasets();
    metrics.blocks.increment(reads as u64);
    metrics.block_bytes.increment(bytes);
    if sorting {
        let cancel = reader.cancel.clone();
        let sorted = tokio::task::spawn_blocking(move || scan.sorted(&kept, skip, &cancel))
            .await
            .map_err(Error::from)??;
        let (scan, matched) = sorted.ok_or(Problem::Budget)?;
        return Ok((scan.rows, matched));
    }
    Ok((scan.rows, total))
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
    use crate::api::datasets::rows::where_fixture;
    use arrow_array::Int64Array;

    /// Runs `window`'s block steps over the fixture split into two blocks.
    fn blocks_window(selection: Selection, skip: u64, length: usize) -> (Vec<u64>, u64) {
        let batch = where_fixture::batch();
        let blocks: Vec<_> = [(0, 3), (3, batch.num_rows())]
            .into_iter()
            .map(|(start, end)| {
                let body = where_fixture::parquet(&batch.slice(start, end - start));
                (body, start as u64, end as u64)
            })
            .collect();
        let sorting = matches!(&selection, Selection::Where { order, .. } if !order.is_empty());
        let cancel = CancellationToken::new();
        let mut scan = Scan {
            selection,
            offset: 0,
            length,
            bytes: 0,
            rows: Vec::new(),
        };
        let mut total = 0;
        if sorting {
            (scan, total) = scan.sorted(&blocks, skip, &cancel).unwrap().unwrap();
        } else {
            for (body, start, end) in blocks {
                let matched;
                (scan, matched) = scan
                    .tally(body, (start, end), (skip, total), &cancel)
                    .unwrap();
                total += matched;
            }
        }
        (scan.rows.iter().map(|row| row.row_idx).collect(), total)
    }

    #[test]
    fn where_windows_match_the_model_for_every_operator_and_order() {
        let mut wrong = Vec::new();
        for case in where_fixture::cases() {
            let found = blocks_window(case.selection, case.skip, case.length);
            if found != case.expected {
                wrong.push((case.name, found, case.expected));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn integer_bounds_exclude_blocks_only_when_no_row_can_match() {
        let bounds = BTreeMap::from([("n".to_owned(), (10, 20))]);
        let compare = |op, n: i64| Condition::Compare {
            column: "n".into(),
            op,
            value: json!(n),
        };
        let not = |c| Condition::Not(Box::new(c));
        let checks = [
            may(&compare(Operator::Gt, 20), &bounds, true),
            may(&not(compare(Operator::Le, 20)), &bounds, true),
            may(&not(compare(Operator::Ge, 10)), &bounds, true),
            may(&compare(Operator::Eq, 15), &bounds, true),
            may(&compare(Operator::Gt, 30), &bounds, false),
            may(&Condition::IsNull("n".into()), &bounds, true),
        ];
        assert_eq!(checks, [false, false, false, true, true, true]);
    }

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
