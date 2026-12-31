use std::path::Path;

use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{
    ClassNames, Compression, Error, Features, Format, INDEX_BYTES, Options, SOURCE_BYTES, convert,
    profile::Profiles,
};
use crate::api::datasets::rows::{Condition, Operator, Predicate, Row, Selection, Sort, variants};

const ROW_BYTES: usize = 1024 * 1024;
const RESULT_BYTES: usize = 4 * 1024 * 1024;
const GROUP_BYTES: i64 = 128 * 1024 * 1024;

fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

pub(in crate::api::datasets) fn scalar(value: &Value) -> Option<(i64, Vec<u8>)> {
    Some(match value {
        Value::Null => (0, Vec::new()),
        Value::Bool(value) => (1, vec![u8::from(*value)]),
        Value::Number(value) => {
            let integral = value
                .as_i64()
                .map(i128::from)
                .or_else(|| value.as_u64().map(i128::from));
            let floating = value.as_f64()?;
            // Integers that round to the same double still have distinct keys.
            // The residual is bounded by one ulp over the JSON integer domain.
            let residual = integral.map_or(0, |number| number - floating as i128);
            let residual = i64::try_from(residual).ok()?;
            let mut key = ordered_float(floating).to_be_bytes().to_vec();
            key.extend(((residual as u64) ^ (1 << 63)).to_be_bytes());
            (2, key)
        }
        Value::String(value) => (3, value.as_bytes().to_vec()),
        Value::Array(_) | Value::Object(_) => return None,
    })
}

pub(in crate::api::datasets) fn ordered_float(value: f64) -> u64 {
    let sign = 1 << 63;
    let bits = if value == 0.0 { 0 } else { value.to_bits() };
    if bits & sign == 0 { bits ^ sign } else { !bits }
}

pub(super) fn build(
    root: &Path,
    paths: &[std::path::PathBuf],
    format: Format,
    compression: Compression,
    options: &Options,
    cancel: &CancellationToken,
) -> Result<u64, Error> {
    let mut db = Connection::open(root.join("rows.sqlite"))?;
    db.execute_batch(
        "PRAGMA page_size=4096;
         PRAGMA journal_mode=OFF;
         PRAGMA temp_store=FILE;
         PRAGMA synchronous=OFF;
         CREATE TABLE rows (ordinal INTEGER PRIMARY KEY, json TEXT NOT NULL);
         CREATE TABLE scalar (
             column_name TEXT NOT NULL, kind INTEGER NOT NULL, value BLOB NOT NULL,
             ordinal INTEGER NOT NULL,
             PRIMARY KEY (column_name, kind, value, ordinal)
         ) WITHOUT ROWID;
         CREATE VIRTUAL TABLE search USING fts5(
             text, column_name UNINDEXED, ordinal UNINDEXED,
             tokenize='trigram case_sensitive 1'
         );",
    )?;
    db.pragma_update(None, "max_page_count", INDEX_BYTES / 4096)?;
    let cancel_sql = cancel.clone();
    db.progress_handler(20_000, Some(move || cancel_sql.is_cancelled()))?;
    let tx = db.transaction()?;
    let mut ordinal = 0i64;
    let mut profiles = Profiles::default();
    let mut classes = ClassNames::new();
    let typed =
        format == Format::Arrow || (format != Format::Parquet && options.features.is_some());
    {
        let mut rows = tx.prepare("INSERT INTO rows VALUES (?1, ?2)")?;
        let mut values = tx.prepare("INSERT INTO scalar VALUES (?1, ?2, ?3, ?4)")?;
        let mut search = tx.prepare("INSERT INTO search VALUES (?1, ?2, ?3)")?;
        let mut add = |row: Value| -> Result<(), Error> {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let fields = row
                .as_object()
                .ok_or(Error::Input("Dataset rows must be objects"))?;
            let json = serde_json::to_string(&row)?;
            if json.len() > ROW_BYTES || fields.len() > 1024 {
                return Err(Error::Input("A dataset row exceeds the indexing limit"));
            }
            rows.execute(params![ordinal, json])?;
            let mut stack = Vec::new();
            for (name, value) in fields {
                stack.push((name.clone(), value, 0));
            }
            let mut visited = 0;
            while let Some((name, value, depth)) = stack.pop() {
                visited += 1;
                if visited > 1024 {
                    return Err(Error::Input("Too many nested fields in a dataset row"));
                }
                if let Value::Object(children) = value
                    && depth < 8
                {
                    let parent = if depth == 0 {
                        format!("/{}", escape(&name))
                    } else {
                        name.clone()
                    };
                    if children.len() + stack.len() + visited > 1024 {
                        return Err(Error::Input("Too many nested fields in a dataset row"));
                    }
                    for (key, item) in children {
                        let path = format!("{parent}/{}", escape(key));
                        if path.len() <= 256 && !fields.contains_key(&path) {
                            stack.push((path, item, depth + 1));
                        }
                    }
                }
                let name = name.as_str();
                let key = scalar(value);
                profiles.observe(
                    name,
                    value,
                    depth == 0,
                    key.as_ref().map(|(_, value)| value.as_slice()),
                );
                if let Some((kind, key)) = key {
                    values.execute(params![name, kind, key, ordinal])?;
                }
                if let Some(text) = value
                    .as_str()
                    .filter(|text| text.chars().take(3).count() == 3)
                {
                    search.execute(params![text.to_lowercase(), name, ordinal])?;
                }
            }
            ordinal = ordinal
                .checked_add(1)
                .ok_or(Error::Input("Too many dataset rows"))?;
            Ok(())
        };
        // `stage` bounds the stored bytes. This bounds what they expand to.
        let mut budget = crab_server_dataset_conversion::Budget::new(SOURCE_BYTES);
        if typed {
            let result = convert::typed(
                paths,
                root.join("converted.parquet"),
                format,
                compression,
                options,
                &mut budget,
                add,
            );
            budget.check().map_err(Error::Input)?;
            classes = result?;
        } else {
            for (i, path) in paths.iter().enumerate() {
                let file = std::fs::File::open(path)?;
                if format == Format::Parquet {
                    let reader = ParquetRecordBatchReaderBuilder::try_new(file)?;
                    if reader.metadata().row_groups().iter().any(|group| {
                        !(0..=GROUP_BYTES).contains(&group.total_byte_size())
                            || group.num_columns() > 1024
                    }) {
                        return Err(Error::Input(
                            "A Parquet row group exceeds the indexing limit",
                        ));
                    }
                    // Never apply the first shard's label order to a file
                    // that lacks the declaration or assigns different IDs.
                    if i == 0 {
                        classes = Features::arrow_class_names(reader.schema());
                    } else if !classes.is_empty() {
                        let next = Features::arrow_class_names(reader.schema());
                        classes.retain(|name, names| next.get(name) == Some(names));
                    }
                    for batch in reader.with_batch_size(512).build()? {
                        convert::index_batch(&batch?, &mut add)?;
                    }
                } else {
                    let input =
                        crab_server_dataset_conversion::open(file, compression, &mut budget)?;
                    let read = convert::read(input, format, options, &mut add);
                    budget.check().map_err(Error::Input)?;
                    read?;
                }
            }
        }
    }
    tx.commit()?;
    profiles.write(&db, root, ordinal as u64, classes, cancel)?;
    if format != Format::Parquet && !typed {
        convert::write(&db, root.join("converted.parquet"), cancel)?;
    }
    db.close().map_err(|(_, error)| error)?;
    Ok(ordinal as u64)
}

fn open(path: &Path, cancel: CancellationToken) -> Result<Connection, Error> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.pragma_update(None, "trusted_schema", false)?;
    db.progress_handler(20_000, Some(move || cancel.is_cancelled()))?;
    Ok(db)
}

/// One `ordinal IN (...)` condition per predicate, with its bindings.
fn conditions(
    predicates: &[Predicate],
) -> Result<(Vec<String>, Vec<rusqlite::types::Value>), Error> {
    let mut values = Vec::new();
    let mut conditions = Vec::new();
    for predicate in predicates {
        let (kind, key) =
            scalar(&predicate.value).ok_or(Error::Input("Only scalar filters are supported"))?;
        let op = match predicate.op {
            Operator::Eq => "=",
            Operator::Ne => "<>",
            Operator::Lt => "<",
            Operator::Le => "<=",
            Operator::Gt => ">",
            Operator::Ge => ">=",
        };
        conditions.push(format!("ordinal IN (SELECT ordinal FROM scalar WHERE column_name = ? AND kind = ? AND value {op} ?)"));
        values.extend([predicate.column.clone().into(), kind.into(), key.into()]);
    }
    Ok((conditions, values))
}

/// A SQL boolean over `rows r` with the bindings it consumes, in order.
/// Columns and literals are always bound, never written into the SQL text.
fn where_clause(
    condition: Option<&Condition>,
    values: &mut Vec<rusqlite::types::Value>,
) -> Result<String, Error> {
    condition.map_or_else(|| Ok("1".to_owned()), |c| sql_condition(c, values))
}

/// Each leaf is 1, 0 or NULL, so SQLite's `AND`, `OR` and `NOT` apply
/// `Condition::eval`'s three-valued logic. A leaf is true for a matching
/// cell, false for another non-null cell of the literal's kind and unknown
/// otherwise. Uncorrelated `IN` subqueries run once and use the scalar index.
fn sql_condition(
    condition: &Condition,
    values: &mut Vec<rusqlite::types::Value>,
) -> Result<String, Error> {
    let invalid = || Error::Input("Only scalar filters are supported");
    let leaf = |values: &mut Vec<rusqlite::types::Value>,
                column: &str,
                kind: i64,
                test: String,
                bindings: Vec<rusqlite::types::Value>| {
        values.extend([column.to_owned().into(), kind.into()]);
        values.extend(bindings);
        values.extend([column.to_owned().into(), kind.into()]);
        format!(
            "(CASE WHEN r.ordinal IN (SELECT ordinal FROM scalar WHERE column_name = ? AND kind = ? AND {test}) THEN 1 \
             WHEN r.ordinal IN (SELECT ordinal FROM scalar WHERE column_name = ? AND kind = ?) THEN 0 END)"
        )
    };
    Ok(match condition {
        Condition::And(a, b) => {
            let a = sql_condition(a, values)?;
            format!("({a} AND {})", sql_condition(b, values)?)
        }
        Condition::Or(a, b) => {
            let a = sql_condition(a, values)?;
            format!("({a} OR {})", sql_condition(b, values)?)
        }
        Condition::Not(inner) => format!("(NOT {})", sql_condition(inner, values)?),
        Condition::IsNull(column) => {
            values.push(column.clone().into());
            "(r.ordinal NOT IN (SELECT ordinal FROM scalar WHERE column_name = ? AND kind <> 0))"
                .to_owned()
        }
        Condition::Compare { column, op, value } => {
            let (kind, key) = scalar(value).filter(|(k, _)| *k != 0).ok_or_else(invalid)?;
            let op = match op {
                Operator::Eq => "=",
                Operator::Ne => "<>",
                Operator::Lt => "<",
                Operator::Le => "<=",
                Operator::Gt => ">",
                Operator::Ge => ">=",
            };
            leaf(
                values,
                column,
                kind,
                format!("value {op} ?"),
                vec![key.into()],
            )
        }
        Condition::In {
            column,
            values: list,
        } => {
            let mut keys = Vec::with_capacity(list.len());
            let mut kinds = list.iter().map(|v| scalar(v).filter(|(k, _)| *k != 0));
            let (kind, first) = kinds.next().flatten().ok_or_else(invalid)?;
            keys.push(first.into());
            for item in kinds {
                // `Condition::eval` takes the list's kind from its first value.
                let (other, key) = item.ok_or_else(invalid)?;
                if other != kind {
                    return Err(invalid());
                }
                keys.push(key.into());
            }
            let marks = vec!["?"; keys.len()].join(", ");
            leaf(values, column, kind, format!("value IN ({marks})"), keys)
        }
        Condition::Like {
            column,
            pattern,
            case_insensitive,
        } => leaf(
            values,
            column,
            3,
            "CAST(value AS TEXT) GLOB ?".to_owned(),
            vec![glob(pattern, *case_insensitive).into()],
        ),
    })
}

/// A `GLOB` pattern with `LIKE` semantics: `%` and `_` become `*` and `?`,
/// GLOB metacharacters match themselves, and case-insensitive letters
/// become classes of `rows::variants`.
fn glob(pattern: &str, case_insensitive: bool) -> String {
    let mut out = String::with_capacity(pattern.len());
    for ch in pattern.chars() {
        match ch {
            '%' => out.push('*'),
            '_' => out.push('?'),
            '*' | '?' | '[' => out.extend(['[', ch, ']']),
            _ => {
                let forms = variants(ch, case_insensitive);
                if forms.len() == 1 {
                    out.push(ch);
                } else {
                    // Case forms are letters, never `]`, `^` or `-`.
                    out.push('[');
                    out.extend(forms);
                    out.push(']');
                }
            }
        }
    }
    out
}

/// Matches `[skip, skip + length)` of a `Where` in `order`, then row order.
/// Sorts keys only and reads row bodies for the window.
///
/// The scalar index has no `(column_name, ordinal)` key, so a join per sort
/// column would scan the column once per row. Instead one grouped pass
/// pivots every sort column's keys by ordinal, and rows with none of them
/// join through the `NOT IN` set, as in `page`.
fn sorted(
    db: &Connection,
    condition: Option<&Condition>,
    order: &[Sort],
    skip: u64,
    length: usize,
) -> Result<Vec<Row>, Error> {
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    let mut pivot = Vec::new();
    let mut absent = String::new();
    let mut columns = Vec::new();
    for (i, sort) in order.iter().enumerate() {
        pivot.push(format!(
            "max(CASE WHEN column_name = ? THEN kind END) AS kind{i}, \
             max(CASE WHEN column_name = ? THEN value END) AS value{i}"
        ));
        values.extend([sort.column.clone().into(), sort.column.clone().into()]);
        absent.push_str(", NULL, NULL");
        columns.push(format!("r.kind{i} AS kind{i}, r.value{i} AS value{i}"));
    }
    values.extend(order.iter().map(|sort| sort.column.clone().into()));
    let marks = vec!["?"; order.len()].join(", ");
    let clause = where_clause(condition, &mut values)?;
    let key = |table: &'static str| {
        move |i: usize| (format!("{table}.kind{i}"), format!("{table}.value{i}"))
    };
    let inner = ranking(order, key("r"), "r");
    let outer = ranking(order, key("w"), "w");
    values.extend([
        i64::try_from(length).unwrap_or(i64::MAX).into(),
        i64::try_from(skip).unwrap_or(i64::MAX).into(),
    ]);
    let statement = format!(
        "WITH keyed AS MATERIALIZED (
            SELECT ordinal, {} FROM scalar
            WHERE column_name IN ({marks}) AND kind <> 0 GROUP BY ordinal
        ), ranked AS (
            SELECT * FROM keyed
            UNION ALL SELECT ordinal{absent} FROM rows WHERE ordinal NOT IN (SELECT ordinal FROM keyed)
        ), winners AS MATERIALIZED (
            SELECT r.ordinal AS ordinal, {} FROM ranked r
            WHERE {clause} ORDER BY {inner} LIMIT ? OFFSET ?
        ) SELECT w.ordinal, rows.json FROM winners w JOIN rows ON rows.ordinal = w.ordinal
        ORDER BY {outer}",
        pivot.join(", "),
        columns.join(", "),
    );
    Ok(collect(db, &statement, values, length)?.0)
}

/// An `ORDER BY` list matching `rows::order`: NULL placement, then kind and
/// key bytes in the sort direction, then the row ordinal of `table`.
fn ranking(order: &[Sort], key: impl Fn(usize) -> (String, String), table: &str) -> String {
    let mut terms: Vec<String> = order
        .iter()
        .enumerate()
        .map(|(i, sort)| {
            let (kind, value) = key(i);
            let nulls = if sort.nulls_first { "DESC" } else { "ASC" };
            let direction = if sort.descending { "DESC" } else { "ASC" };
            format!("({kind} IS NULL) {nulls}, {kind} {direction}, {value} {direction}")
        })
        .collect();
    terms.push(format!("{table}.ordinal"));
    terms.join(", ")
}

/// Reads `(ordinal, json)` records until `length` rows or the result byte
/// limit. Returns the rows and the ordinal of the first record left out.
fn collect(
    db: &Connection,
    statement: &str,
    bindings: Vec<rusqlite::types::Value>,
    length: usize,
) -> Result<(Vec<Row>, Option<u64>), Error> {
    let mut query = db.prepare(statement)?;
    let mut found = query.query(rusqlite::params_from_iter(bindings))?;
    let mut page = Vec::with_capacity(length);
    let mut bytes = 0;
    while let Some(record) = found.next()? {
        let ordinal: u64 = record.get(0)?;
        let json: String = record.get(1)?;
        bytes += json.len() + 64;
        if page.len() == length || bytes > RESULT_BYTES {
            return Ok((page, Some(ordinal)));
        }
        page.push(Row {
            row_idx: ordinal,
            row: serde_json::from_str(&json)?,
        });
    }
    Ok((page, None))
}

/// Returns matches `[skip, skip + length)` of `selection` in ordinal or sort
/// order, and the number of matches. Stops short at the result byte limit.
pub(super) fn window(
    path: &Path,
    selection: Selection,
    skip: u64,
    length: usize,
    cancel: CancellationToken,
) -> Result<(Vec<Row>, u64), Error> {
    let db = open(path, cancel.clone())?;
    let (matched, mut values) = match &selection {
        Selection::Rows => ("SELECT ordinal FROM rows".to_owned(), Vec::new()),
        Selection::Search { term, column } => {
            let needle = format!("\"{}\"", term.replace('"', "\"\""));
            let column = column
                .clone()
                .map_or(rusqlite::types::Value::Null, Into::into);
            (
                "SELECT DISTINCT ordinal FROM search
                 WHERE search MATCH ? AND (? IS NULL OR column_name = ?)"
                    .to_owned(),
                vec![needle.into(), column.clone(), column],
            )
        }
        Selection::Filter { predicates, .. } => {
            let (conditions, values) = conditions(predicates)?;
            let clause = if conditions.is_empty() {
                "1".to_owned()
            } else {
                conditions.join(" AND ")
            };
            (format!("SELECT ordinal FROM rows WHERE {clause}"), values)
        }
        Selection::Where { condition, .. } => {
            let mut values = Vec::new();
            let clause = where_clause(condition.as_ref(), &mut values)?;
            (
                format!("SELECT r.ordinal AS ordinal FROM rows r WHERE {clause}"),
                values,
            )
        }
    };
    let total: u64 = db.query_row(
        &format!("SELECT count(*) FROM ({matched})"),
        rusqlite::params_from_iter(values.iter()),
        |row| row.get(0),
    )?;
    if matches!(selection, Selection::Filter { sort: Some(_), .. }) {
        // Sorted pages already offset by rank.
        drop(db);
        return Ok((page(path, selection, skip, length, cancel)?.0, total));
    }
    if let Selection::Where { condition, order } = &selection
        && !order.is_empty()
    {
        let rows = sorted(&db, condition.as_ref(), order, skip, length)?;
        return Ok((rows, total));
    }
    let offset = i64::try_from(skip).unwrap_or(i64::MAX);
    values.extend([
        i64::try_from(length).unwrap_or(i64::MAX).into(),
        offset.into(),
    ]);
    let statement = format!(
        "SELECT r.ordinal, r.json FROM ({matched} ORDER BY ordinal LIMIT ? OFFSET ?) h
         JOIN rows r USING (ordinal) ORDER BY r.ordinal"
    );
    Ok((collect(&db, &statement, values, length)?.0, total))
}

pub(super) fn page(
    path: &Path,
    selection: Selection,
    offset: u64,
    length: usize,
    cancel: CancellationToken,
) -> Result<(Vec<Row>, Option<u64>), Error> {
    let Ok(offset) = i64::try_from(offset) else {
        return Ok((Vec::new(), None));
    };
    let db = open(path, cancel)?;
    let limit = (length + 1) as i64;
    let mut sorted = false;
    let statement;
    let bindings: Vec<rusqlite::types::Value>;
    match selection {
        Selection::Rows => {
            statement =
                "SELECT ordinal, json FROM rows WHERE ordinal >= ?1 ORDER BY ordinal LIMIT ?2"
                    .to_owned();
            bindings = vec![offset.into(), limit.into()];
        }
        Selection::Search { term, column } => {
            let needle = format!("\"{}\"", term.replace('"', "\"\""));
            // FTS returns matching fields, so deduplicate row ordinals before
            // applying the page limit. The row body is read only for winners.
            statement = "SELECT r.ordinal, r.json FROM (
                SELECT DISTINCT ordinal FROM search
                WHERE search MATCH ?1 AND ordinal >= ?2 AND (?3 IS NULL OR column_name = ?3)
                ORDER BY ordinal LIMIT ?4
            ) h JOIN rows r ON r.ordinal = h.ordinal ORDER BY r.ordinal"
                .to_owned();
            bindings = vec![
                needle.into(),
                offset.into(),
                column.map_or(rusqlite::types::Value::Null, Into::into),
                limit.into(),
            ];
        }
        Selection::Filter { predicates, sort } => {
            let (conditions, mut values) = conditions(&predicates)?;
            if let Some(Sort {
                column,
                descending,
                nulls_first,
            }) = sort
            {
                sorted = true;
                let direction = if descending { "DESC" } else { "ASC" };
                let nulls = if nulls_first { "DESC" } else { "ASC" };
                let clause = if conditions.is_empty() {
                    String::new()
                } else {
                    format!("WHERE {}", conditions.join(" AND "))
                };
                // Sort keys only, then fetch the winning rows. Ordinals break ties
                // and identify source rows even though pagination now uses rank.
                let order = format!(
                    "kind IS NULL, (kind = 0) {nulls}, kind {direction}, value {direction}, ordinal"
                );
                statement = format!("WITH keys AS MATERIALIZED (
                    SELECT ordinal, kind, value FROM scalar WHERE column_name = ?
                ), ranked AS (
                    SELECT ordinal, kind, value FROM keys
                    UNION ALL SELECT ordinal, NULL, NULL FROM rows WHERE ordinal NOT IN (SELECT ordinal FROM keys)
                ), winners AS MATERIALIZED (
                    SELECT ordinal, kind, value FROM ranked {clause} ORDER BY {order} LIMIT ? OFFSET ?
                ) SELECT winners.ordinal, rows.json FROM winners JOIN rows USING(ordinal) ORDER BY {order}");
                values.insert(0, column.into());
                values.extend([limit.into(), offset.into()]);
            } else {
                let clause = conditions.join(" AND ");
                statement = format!(
                    "SELECT ordinal, json FROM rows WHERE {clause} AND ordinal >= ? ORDER BY ordinal LIMIT ?"
                );
                values.extend([offset.into(), limit.into()]);
            }
            bindings = values;
        }
        // Only the Hub facade builds `Where`, and it reads through `window`.
        Selection::Where { .. } => return Err(Error::Invalid),
    }
    let (page, stopped) = collect(&db, &statement, bindings, length)?;
    let next = stopped.map(|ordinal| {
        if sorted {
            offset as u64 + page.len() as u64
        } else {
            ordinal
        }
    });
    Ok((page, next))
}

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;
