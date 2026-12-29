use std::{collections::BTreeMap, fs, path::Path as FsPath};

use rusqlite::{Connection, params};
use serde_json::{Number, Value};

use super::*;
use crate::cells::repository::dataset_exports::{Field as ExportField, Schema as ExportSchema};

const MAX_COLUMNS: usize = 256;
const MAX_NAME_BYTES: usize = 256;
const MAX_CATEGORY_BYTES: usize = 128;
const TOP_CATEGORIES: usize = 10;
const BINS: usize = 10;

#[derive(Default)]
pub(super) struct Profiles {
    columns: BTreeMap<String, ObservedColumn>,
    truncated: bool,
}

#[derive(Default)]
struct ObservedColumn {
    source: Option<ExportField>,
    nulls: u64,
    counts: TypeCounts,
    numeric: Option<Extrema>,
}

struct Extrema {
    min: (Vec<u8>, Number),
    max: (Vec<u8>, Number),
}

#[derive(Default, Deserialize, Serialize)]
struct TypeCounts {
    boolean: u64,
    number: u64,
    text: u64,
    array: u64,
    object: u64,
}

#[derive(Deserialize, Serialize)]
struct Profile {
    #[serde(default)]
    export_schema: Option<ExportSchema>,
    #[serde(default, skip_serializing_if = "ClassNames::is_empty")]
    class_names: ClassNames,
    rows: u64,
    truncated: bool,
    columns: Vec<Column>,
}

#[derive(Deserialize, Serialize)]
struct Column {
    name: String,
    absent: u64,
    nulls: u64,
    types: TypeCounts,
    numeric: Option<Distribution>,
    categories: Vec<Category>,
}

#[derive(Deserialize, Serialize)]
struct Distribution {
    min: String,
    max: String,
    bins: Vec<Bin>,
}

#[derive(Deserialize, Serialize)]
struct Bin {
    lower: f64,
    upper: f64,
    count: u64,
}

#[derive(Deserialize, Serialize)]
struct Category {
    value: Value,
    count: u64,
}

impl Profiles {
    pub(super) fn observe(
        &mut self,
        name: &str,
        value: &Value,
        top_level: bool,
        scalar: Option<&[u8]>,
    ) {
        let column = if let Some(column) = self.columns.get_mut(name) {
            column
        } else {
            if self.columns.len() == MAX_COLUMNS || name.len() > MAX_NAME_BYTES {
                self.truncated = true;
                return;
            }
            self.columns.entry(name.to_owned()).or_default()
        };
        // Filter paths and literal field names can both look like /a/b.
        // Only source fields belong in exports, with their original types.
        if top_level {
            let kind = ExportField::of(value);
            column.source = Some(column.source.map_or(kind, |old| old.merge(kind)));
        }
        match value {
            Value::Null => column.nulls += 1,
            Value::Bool(_) => column.counts.boolean += 1,
            Value::Number(number) => {
                column.counts.number += 1;
                if let Some(key) = scalar {
                    let range = column.numeric.get_or_insert_with(|| Extrema {
                        min: (key.to_vec(), number.clone()),
                        max: (key.to_vec(), number.clone()),
                    });
                    if key < range.min.0.as_slice() {
                        range.min = (key.to_vec(), number.clone());
                    }
                    if key > range.max.0.as_slice() {
                        range.max = (key.to_vec(), number.clone());
                    }
                }
            }
            Value::String(_) => column.counts.text += 1,
            Value::Array(_) => column.counts.array += 1,
            Value::Object(_) => column.counts.object += 1,
        }
    }

    pub(super) fn write(
        self,
        db: &Connection,
        root: &FsPath,
        rows: u64,
        class_names: ClassNames,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let mut categories = db.prepare(
            "SELECT kind, value, count(*) AS occurrences FROM scalar
             WHERE column_name = ?1 AND kind IN (1, 3) AND length(value) <= ?2
             GROUP BY kind, value ORDER BY occurrences DESC, kind, value LIMIT ?3",
        )?;
        let mut range = db.prepare(
            "SELECT count(*) FROM scalar
             WHERE column_name = ?1 AND kind = 2 AND value >= ?2 AND value < ?3",
        )?;
        let mut export_schema = ExportSchema::new();
        let mut columns = Vec::with_capacity(self.columns.len());
        for (name, observed) in self.columns {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(kind) = observed.source {
                export_schema.insert(name.clone(), kind);
            }
            let types = observed.counts;
            let present = observed.nulls
                + types.boolean
                + types.number
                + types.text
                + types.array
                + types.object;
            let absent = rows.checked_sub(present).ok_or(Error::Invalid)?;
            let numeric = observed
                .numeric
                .map(|extrema| extrema.distribution(&mut range, &name, types.number))
                .transpose()?;
            let mut top = Vec::new();
            if types.boolean > 0 || types.text > 0 {
                let mut groups =
                    categories.query(params![name, MAX_CATEGORY_BYTES, TOP_CATEGORIES])?;
                while let Some(entry) = groups.next()? {
                    let kind: i64 = entry.get(0)?;
                    let raw: Vec<u8> = entry.get(1)?;
                    let value = if kind == 1 {
                        Value::Bool(raw == [1])
                    } else {
                        Value::String(String::from_utf8(raw).map_err(|_| Error::Invalid)?)
                    };
                    top.push(Category {
                        value,
                        count: entry.get(2)?,
                    });
                }
            }
            columns.push(Column {
                name,
                absent,
                nulls: observed.nulls,
                types,
                numeric,
                categories: top,
            });
        }
        let profile = Profile {
            export_schema: (!self.truncated).then_some(export_schema),
            class_names,
            rows,
            truncated: self.truncated,
            columns,
        };
        fs::write(root.join("profile.json"), serde_json::to_vec(&profile)?)?;
        Ok(())
    }
}

impl Extrema {
    fn distribution(
        self,
        query: &mut rusqlite::Statement<'_>,
        name: &str,
        numeric_count: u64,
    ) -> Result<Distribution, Error> {
        let min = self.min.1.as_f64().ok_or(Error::Invalid)?;
        let max = self.max.1.as_f64().ok_or(Error::Invalid)?;
        let mut bins = Vec::new();
        let mut lower = min;
        let mut remaining = numeric_count;
        for index in 1..BINS {
            let ratio = index as f64 / BINS as f64;
            let upper = min * (1.0 - ratio) + max * ratio;
            if !(lower < upper && upper < max) {
                continue;
            }
            // The first eight bytes sort by float value. Short prefixes place
            // all tie-breaking integer keys on the same side of a bin edge.
            let low = db::ordered_float(lower).to_be_bytes();
            let high = db::ordered_float(upper).to_be_bytes();
            let count: u64 = query.query_row(params![name, low, high], |row| row.get(0))?;
            remaining = remaining.checked_sub(count).ok_or(Error::Invalid)?;
            bins.push(Bin {
                lower,
                upper,
                count,
            });
            lower = upper;
        }
        bins.push(Bin {
            lower,
            upper: max,
            count: remaining,
        });
        Ok(Distribution {
            min: self.min.1.to_string(),
            max: self.max.1.to_string(),
            bins,
        })
    }
}

/// Reads and verifies a Ready Split's profile artifact with one bounded `GET`.
async fn load(
    repo: &Repository,
    key: &Key,
    artifact: &Artifact,
    rows: u64,
) -> Result<Profile, Problem> {
    if artifact.bytes == 0 || artifact.bytes > PROFILE_BYTES {
        return Err(Error::Invalid.into());
    }
    let path = repo.layout.repo_path(&artifact.path(key));
    let body = repo
        .store
        .get_immutable_bounded(&path, artifact.bytes)
        .await
        .map_err(Error::from)?;
    if body.len() as u64 != artifact.bytes || blake3::hash(&body).as_bytes() != &artifact.digest {
        return Err(Error::Invalid.into());
    }
    let profile: Profile = serde_json::from_slice(&body).map_err(Error::from)?;
    if profile.rows != rows {
        return Err(Error::Invalid.into());
    }
    Ok(profile)
}

pub(in crate::api::datasets) async fn export_schema(
    server: &Server,
    repo: &Repository,
    key: &Key,
    receipt: &Receipt,
    columns: Option<&str>,
) -> Result<ExportSchema, Problem> {
    match receipt {
        Receipt::Sharded { root, .. } => {
            sharded::export_schema(&server.dataset_indexes.sharded, repo, root, columns).await
        }
        _ if columns.is_some() => Err(Problem::Capability),
        Receipt::Ready { profile, rows, .. } => {
            let profile = load(repo, key, profile, *rows).await?;
            profile.export_schema.ok_or_else(||input("This profile has no complete export schema. Prepare the split again or choose JSONL."))
        }
        Receipt::Columnar { root, rows, .. } => {
            let stats = columnar::load(server, repo, root).await?.stats;
            if stats.rows != *rows {
                return Err(Error::Invalid.into());
            }
            Ok(stats.export_schema())
        }
        Receipt::Failed { message } => Err(Problem::Conversion(message.clone())),
        Receipt::Search { .. } => Err(Problem::Capability),
    }
}

pub(in crate::api::datasets) async fn monitor_classes(
    server: &Server,
    repo: &Repository,
    key: &Key,
    receipt: &Receipt,
) -> Result<BTreeMap<String, Vec<u64>>, Problem> {
    let names = match receipt {
        Receipt::Ready { profile, rows, .. } => {
            let profile = load(repo, key, profile, *rows).await?;
            if profile.truncated {
                return Err(input("Detailed checks need a complete profile"));
            }
            profile.class_names
        }
        Receipt::Columnar { root, rows, .. } => {
            let summary = columnar::load(server, repo, root).await?.stats;
            if summary.rows != *rows {
                return Err(Error::Invalid.into());
            }
            summary.class_names
        }
        _ => return Err(input("Detailed checks require a version 1 split")),
    };
    if names.values().map(Vec::len).sum::<usize>() > 4096 {
        return Err(Problem::Budget);
    }
    Ok(names
        .into_iter()
        .map(|(name, labels)| (name, vec![0; labels.len()]))
        .collect())
}

/// Returns the profile columns of a prepared Split in the Data Studio
/// `/profile` shape, and whether the profile leaves anything out.
///
/// Every profile covers all rows. A Ready profile is partial when it stopped
/// adding columns at its column limit. A sharded inventory prepared without
/// field statistics has only its row count.
pub(in crate::api::datasets) async fn statistics(
    server: &Server,
    repo: &Repository,
    key: &Key,
    receipt: &Receipt,
) -> Result<(Vec<Value>, bool), Problem> {
    match receipt {
        Receipt::Ready { profile, rows, .. } => {
            let profile = load(repo, key, profile, *rows).await?;
            let columns = profile
                .columns
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()
                .map_err(Error::from)?;
            Ok((columns, profile.truncated))
        }
        Receipt::Columnar { root, rows, .. } => {
            let summary = columnar::load(server, repo, root).await?.stats;
            if summary.rows != *rows {
                return Err(Error::Invalid.into());
            }
            Ok((summary.profile(), false))
        }
        Receipt::Sharded { root, rows, .. } => {
            let summary =
                sharded::summary(&server.dataset_indexes.sharded, repo, root, *rows).await?;
            let partial = summary.fields.is_empty() && *rows > 0;
            Ok((summary.profile(), partial))
        }
        Receipt::Search { .. } => Err(Problem::Capability),
        Receipt::Failed { message } => Err(Problem::Conversion(message.clone())),
    }
}

pub(in crate::api::datasets) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Selector>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let read = async {
        let (key, data) = resolve_open(&server, &repo, &params, &cancel).await?;
        if let Some(table) = data.lance(&key).cloned() {
            let result = lance::profile(&server, &principal, &repo, &data, &table, &cancel).await;
            data.operation.finish(Ok(())).await?;
            let summary = result?;
            app::membership(&server, &principal, &repo).await?;
            return Ok(no_store(Json(json!({
                "state":"ready","commit":key.commit.to_string(),"config":key.config,"split":key.split,
                "rows":summary.rows,"truncated":false,"lance":table,"columns":summary.profile(),
            }))));
        }
        data.operation.finish(Ok(())).await?;
        let state = observe(&server, &repo, &key).await?;
        app::membership(&server, &principal, &repo).await?;
        let (artifact, rows) = match state {
            Some(Status::Complete(Receipt::Ready { profile, rows, .. })) => (profile, rows),
            Some(Status::Complete(Receipt::Columnar { rows, root, .. })) => {
                let summary = columnar::load(&server, &repo, &root).await?.stats;
                if summary.rows != rows {
                    return Err(Error::Invalid.into());
                }
                app::membership(&server, &principal, &repo).await?;
                return Ok(no_store(Json(json!({
                    "state":"ready","commit":key.commit.to_string(),"config":key.config,"split":key.split,
                    "rows":rows,"truncated":false,"columnar":true,"columns":summary.profile(),
                    "class_names":summary.class_names,
                }))));
            }
            Some(Status::Complete(Receipt::Sharded { root, rows, .. })) => {
                let summary =
                    sharded::summary(&server.dataset_indexes.sharded, &repo, &root, rows).await?;
                app::membership(&server, &principal, &repo).await?;
                return Ok(no_store(Json(json!({
                    "state":"ready","commit":key.commit.to_string(),"config":key.config,"split":key.split,
                    "rows":rows,"truncated":false,"sharded":true,"columns":summary.profile(),
                }))));
            }
            Some(Status::Complete(Receipt::Failed { message })) => return Ok(failed(message)),
            waiting => return Ok(pending(waiting)),
        };
        let profile = load(&repo, &key, &artifact, rows).await?;
        app::membership(&server, &principal, &repo).await?;
        Ok::<_, Problem>(no_store(Json(json!({
            "state": "ready", "commit": key.commit.to_string(), "config": key.config, "split": key.split,
            "rows": rows, "truncated": profile.truncated, "columns": profile.columns,
            "class_names": profile.class_names,
        }))))
    };
    let response = tokio::time::timeout(DEADLINE, read)
        .await
        .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}
