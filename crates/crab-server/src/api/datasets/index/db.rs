use std::{io::BufReader, path::Path};

use parquet::file::{reader::FileReader, serialized_reader::SerializedFileReader};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{Error, Format, INDEX_BYTES, convert, profile::Profiles};
use crate::api::datasets::rows::{Operator, Row, Selection};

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

pub(super) fn ordered_float(value: f64) -> u64 {
    let sign = 1 << 63;
    let bits = if value == 0.0 { 0 } else { value.to_bits() };
    if bits & sign == 0 { bits ^ sign } else { !bits }
}

pub(super) fn build(
    root: &Path,
    paths: &[std::path::PathBuf],
    format: Format,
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
                profiles.observe(name, value, key.as_ref().map(|(_, value)| value.as_slice()));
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
        for path in paths {
            if matches!(format, Format::Parquet) {
                let input = SerializedFileReader::new(std::fs::File::open(path)?)?;
                for index in 0..input.num_row_groups() {
                    let group = input.get_row_group(index)?;
                    if !(0..=GROUP_BYTES).contains(&group.metadata().total_byte_size())
                        || group.num_columns() > 1024
                    {
                        return Err(Error::Input(
                            "A Parquet row group exceeds the indexing limit",
                        ));
                    }
                    for row in group.get_row_iter(None)? {
                        add(row?.to_json_value())?;
                    }
                }
            } else {
                convert::read(BufReader::new(std::fs::File::open(path)?), format, &mut add)?;
            }
        }
    }
    tx.commit()?;
    profiles.write(&db, root, ordinal as u64, cancel)?;
    if !matches!(format, Format::Parquet) {
        convert::write(&db, root.join("converted.parquet"), cancel)?;
    }
    db.close().map_err(|(_, error)| error)?;
    Ok(ordinal as u64)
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
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.pragma_update(None, "trusted_schema", false)?;
    db.progress_handler(20_000, Some(move || cancel.is_cancelled()))?;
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
            let mut values = Vec::<rusqlite::types::Value>::new();
            let mut conditions = Vec::new();
            for predicate in predicates {
                let (kind, key) = scalar(&predicate.value)
                    .ok_or(Error::Input("Only scalar filters are supported"))?;
                let op = match predicate.op {
                    Operator::Eq => "=",
                    Operator::Ne => "<>",
                    Operator::Lt => "<",
                    Operator::Le => "<=",
                    Operator::Gt => ">",
                    Operator::Ge => ">=",
                };
                conditions.push(format!("ordinal IN (SELECT ordinal FROM scalar WHERE column_name = ? AND kind = ? AND value {op} ?)"));
                values.extend([predicate.column.into(), kind.into(), key.into()]);
            }
            if let Some((column, descending)) = sort {
                sorted = true;
                let direction = if descending { "DESC" } else { "ASC" };
                let clause = if conditions.is_empty() {
                    String::new()
                } else {
                    format!("WHERE {}", conditions.join(" AND "))
                };
                // Sort keys only, then fetch the winning rows. Ordinals break ties
                // and identify source rows even though pagination now uses rank.
                let order = format!("kind IS NULL, kind {direction}, value {direction}, ordinal");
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
    }
    let mut query = db.prepare(&statement)?;
    let mut found = query.query(rusqlite::params_from_iter(bindings))?;
    let mut page = Vec::with_capacity(length);
    let mut bytes = 0;
    while let Some(record) = found.next()? {
        let ordinal: u64 = record.get(0)?;
        let json: String = record.get(1)?;
        bytes += json.len() + 64;
        if page.len() == length || bytes > RESULT_BYTES {
            let next = if sorted {
                offset as u64 + page.len() as u64
            } else {
                ordinal
            };
            return Ok((page, Some(next)));
        }
        page.push(Row {
            row_idx: ordinal,
            row: serde_json::from_str(&json)?,
        });
    }
    Ok((page, None))
}
