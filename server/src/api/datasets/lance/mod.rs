//! Pinned Lance tables use the same snapshot and range authority as Parquet.
use arrow_array::RecordBatch;
use arrow_ipc::reader::StreamReader;
use arrow_json::writer::{JsonArray, WriterBuilder};
use serde_json::Value;

use super::*;
use crate::api::dataset_timing::ReadTiming;
use index::Error;

mod catalog;
mod commit;
mod managed;
pub(super) use managed::current_placement;
#[cfg(test)]
pub(super) use managed::reconcile;
pub(crate) use managed::recover_lance_publications;
mod nearest;
mod releases;
pub(super) use releases::resolve as resolve_release;
pub(super) mod worker;

pub(crate) use catalog::{catalog_read, managed_write};

pub(super) fn routes() -> Router<Arc<Server>> {
    catalog::routes()
        .merge(commit::routes())
        .merge(managed::routes())
        .merge(nearest::routes())
        .merge(releases::routes())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    format: Format,
    pub(super) path: String,
    pub(super) table_version: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Lance,
}

impl Declaration {
    pub(super) fn validate(&self) -> Result<(), Problem> {
        dataset_path(&self.path)?;
        if self.path.contains([':', '\\'])
            || self.path.chars().any(char::is_control)
            || !self
                .table_version
                .parse::<i64>()
                .is_ok_and(|v| v > 0 && v.to_string() == self.table_version)
        {
            return Err(Problem::Manifest(None));
        }
        Ok(())
    }
}

pub(super) enum Scan<'a> {
    Nearest(&'a [u8]),
    Edit(&'a [u8]),
    Validate(&'a commit::Files),
    Append(&'a [crate::cells::repository::lance::Entry]),
    Snapshot(&'a [crate::cells::repository::lance::Entry], u64, usize),
    Normalize(&'a [u8]),
    Seal(&'a [u8]),
    Unseal(&'a [u8]),
    Parquet(&'a [u8], &'a [u8]),
    Schema,
    Page(u64, usize, &'a [usize]),
    Profile(&'a [usize]),
    Segment(u64, usize, &'a [usize]),
    Sql(&'a str),
}

pub(super) fn decode(bytes: &[u8], limit: usize) -> Result<RecordBatch, Error> {
    let mut stream = StreamReader::try_new(bytes, None)?;
    let batch = stream.next().ok_or(Error::Invalid)??;
    if stream.next().is_some() || batch.num_columns() > 64 || batch.num_rows() > limit {
        return Err(Error::Invalid);
    }
    Ok(batch)
}

async fn run(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    data: &Dataset,
    table: &Declaration,
    cancel: &CancellationToken,
    scan: Scan<'_>,
) -> Result<(u64, Vec<u8>), Problem> {
    let _request = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    let timing = ReadTiming::default();
    let admission = rows::PageAdmission::new(&timing);
    admission.acquire(server).await?;
    app::membership(server, principal, repo).await?;
    let reader = sharded::Reader::new(
        server,
        principal,
        repo,
        data,
        cancel,
        &server.dataset_indexes.projections,
        Some(&admission),
    );
    worker::scan(&reader, Some(table), scan).await
}

pub(super) async fn sql(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    data: &Dataset,
    table: &Declaration,
    cancel: &CancellationToken,
    query: &str,
) -> Result<(u64, Value), Problem> {
    let (total, bytes) = run(
        server,
        principal,
        repo,
        data,
        table,
        cancel,
        Scan::Sql(query),
    )
    .await?;
    let rows = tokio::task::spawn_blocking(move || serde_json::from_slice::<Vec<Value>>(&bytes))
        .await
        .map_err(Error::from)?
        .map_err(Error::from)?;
    Ok((total, Value::Array(rows)))
}

pub(super) async fn profile(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    data: &Dataset,
    table: &Declaration,
    cancel: &CancellationToken,
) -> Result<index::Stats, Problem> {
    let (total, bytes) = run(
        server,
        principal,
        repo,
        data,
        table,
        cancel,
        Scan::Profile(&[]),
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let batch = decode(&bytes, 16384)?;
        if batch.num_rows() as u64 != total {
            return Err(Error::Invalid.into());
        }
        let mut stats = index::Stats::default();
        stats.observe(&batch)?;
        Ok(stats)
    })
    .await
    .map_err(Error::from)?
}

pub(super) async fn status(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    data: &Dataset,
    table: &Declaration,
    cancel: &CancellationToken,
) -> Result<Response, Problem> {
    let (rows, bytes) = run(server, principal, repo, data, table, cancel, Scan::Schema).await?;
    let columns = tokio::task::spawn_blocking(move || {
        let schema = decode(&bytes, 0)?.schema();
        let mut names = HashSet::new();
        let mut columns = Vec::new();
        for (i, field) in schema.fields().iter().enumerate() {
            let name = field.name();
            if name.is_empty()
                || name.len() > 256
                || name.chars().any(char::is_control)
                || !names.insert(name)
            {
                return Err(Error::Input("Invalid Lance column name"));
            }
            columns.push(json!({"id": i+1, "name":name, "type":field.data_type().to_string()}));
        }
        Ok(columns)
    })
    .await
    .map_err(Error::from)??;
    Ok(no_store(Json(json!({
        "state":"ready", "commit":data.snapshot.commit_oid().to_string(),
        "rows":rows, "columns":columns, "converted_parquet":false, "lance":table,
    }))))
}

fn projection(columns: Option<&str>) -> Result<Vec<usize>, Problem> {
    let Some(raw) = columns else {
        return Ok(Vec::new());
    };
    let invalid = || input("Pass unique Lance column IDs from the dataset schema");
    if raw.len() > 256 {
        return Err(invalid());
    }
    let mut ids = Vec::new();
    for field in raw.split(',') {
        let id = field.parse::<usize>().map_err(|_| invalid())?;
        if !(1..=64).contains(&id) || ids.contains(&id) {
            return Err(invalid());
        }
        ids.push(id);
    }
    Ok(ids)
}

pub(super) async fn page(
    reader: &sharded::Reader<'_>,
    table: &Declaration,
    selection: rows::Selection,
    query: sharded::Query,
) -> Result<rows::Page, Problem> {
    if query.cursor.is_some() || matches!(selection, rows::Selection::Filter { sort: Some(_), .. })
    {
        return Err(Problem::Capability);
    }
    let offset = query.offset.unwrap_or(0);
    if offset >= 1 << 53 {
        return Err(input("Invalid row offset"));
    }
    let ids = projection(query.columns.as_deref())?;
    // A predicate may refer to a hidden column. Test it against the original
    // live rows and project the results, keeping their source ordinals.
    let filtered = !matches!(selection, rows::Selection::Rows);
    let requested = if filtered { &[][..] } else { ids.as_slice() };
    let (total, bytes) = worker::scan(
        reader,
        Some(table),
        Scan::Page(offset, query.length, requested),
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let batch = decode(&bytes, 100)?;
        let count = batch.num_rows() as u64;
        if count != total.saturating_sub(offset).min(query.length as u64) {
            return Err(Error::Invalid.into());
        }
        let schema = batch.schema();
        let mut keep = HashSet::new();
        if filtered {
            for id in ids {
                let field = schema
                    .fields()
                    .get(id - 1)
                    .ok_or_else(|| input("Unknown Lance column"))?;
                keep.insert(field.name());
            }
        }
        let mut writer = WriterBuilder::new()
            .with_explicit_nulls(true)
            .build::<_, JsonArray>(Vec::new());
        writer.write(&batch).map_err(Error::from)?;
        writer.finish().map_err(Error::from)?;
        let json = writer.into_inner();
        if json.len() > (4 << 20) - 8192 {
            return Err(Problem::Budget);
        }
        let values: Vec<Value> = serde_json::from_slice(&json).map_err(Error::from)?;
        let mut rows = Vec::new();
        for (i, mut row) in values.into_iter().enumerate() {
            if !rows::matches_row(&row, &selection) {
                continue;
            }
            if !keep.is_empty() {
                row.as_object_mut()
                    .ok_or(Error::Invalid)?
                    .retain(|key, _| keep.contains(key));
            }
            rows.push(rows::Row {
                row_idx: offset + i as u64,
                row,
            });
        }
        let end = offset + count;
        Ok(rows::Page::Ready {
            rows,
            next_offset: (end < total).then_some(end),
            next_cursor: None,
        })
    })
    .await
    .map_err(Error::from)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_three_allows_mixed_sources_without_ambiguous_fields() {
        let mut doc = json!({"version":3,"configurations":[{"name":"survey","splits":[
            {"name":"train","format":"lance","path":"data/train.lance","table_version":"42"},
            {"name":"test","files":["data/test.parquet"]},
            {"name":"valid","format":"parquet","schema":"schema.json","inventory":"inventory.json"}
        ]}]});
        let parsed = Manifest::parse(&doc.to_string()).unwrap();
        assert!(parsed.splits().all(|s| s.viewer));
        for (key, value) in [
            ("files", json!(["file.parquet"])),
            ("schema", json!("schema.json")),
            ("path", json!("../data")),
            ("path", json!("s3://external")),
            ("table_version", json!(2)),
            ("table_version", json!("0")),
            ("table_version", json!("01")),
            ("table_version", json!("9223372036854775808")),
        ] {
            let mut invalid = doc.clone();
            invalid["configurations"][0]["splits"][0][key] = value;
            assert!(Manifest::parse(&invalid.to_string()).is_err(), "{invalid}");
        }
        doc["version"] = json!(2);
        assert!(Manifest::parse(&doc.to_string()).is_err());
    }
}
