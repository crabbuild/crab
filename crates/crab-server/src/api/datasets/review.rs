//! Complete, bounded comparisons of immutable prepared splits.
use super::*;
use crate::cells::repository::dataset_jobs::{Receipt, Status};
use serde_json::Value;
use std::collections::HashMap;

const MAX_ROWS: u64 = 250_000;
const MAX_BYTES: usize = 256 << 20;
const EXAMPLES: usize = 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    rev: String,
    base: Option<String>,
    config: String,
    split: String,
    keys: String,
}

#[derive(Default)]
struct Scan {
    rows: u64,
    bytes: usize,
    records: HashMap<[u8; 32], (u64, [u8; 32])>,
    duplicates: u64,
    examples: Vec<Value>,
}

// Match the viewer's semantic equality. Sort object fields recursively,
// retain array order and leave integer tokens out of floating-point conversion.
fn normalize(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.sort_keys();
            for child in object.values_mut() {
                normalize(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                normalize(child);
            }
        }
        Value::Number(n) if n.is_f64() => {
            if let Some(number) = n
                .as_f64()
                .filter(|x| x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_991.0)
            {
                *value = Value::from(number as i64);
            }
        }
        _ => {}
    }
}

impl Scan {
    fn add(&mut self, mut item: rows::Row, keys: &[String]) -> Result<(), Problem> {
        if item.row_idx != self.rows || !item.row.is_object() {
            return Err(index::Error::Invalid.into());
        }
        normalize(&mut item.row);
        let raw = serde_json::to_vec(&item.row).map_err(index::Error::from)?;
        self.bytes += raw.len();
        if self.bytes > MAX_BYTES || self.rows >= MAX_ROWS {
            return Err(Problem::Budget);
        }
        let digest = *blake3::hash(&raw).as_bytes();
        let key = if keys.is_empty() {
            digest
        } else {
            let mut fields = Vec::with_capacity(keys.len());
            for name in keys {
                let field = &item.row[name];
                if field.is_null()
                    || field.is_object()
                    || field.is_array()
                    || field
                        .as_number()
                        .is_some_and(|n| n.is_f64() && n.as_f64().is_some_and(|x| x.fract() == 0.0))
                {
                    return Err(Problem::Conversion(format!(
                        "Row {} needs a non-null scalar key with exact numeric precision",
                        self.rows + 1
                    )));
                }
                fields.push(field);
            }
            *blake3::hash(&serde_json::to_vec(&fields).map_err(index::Error::from)?).as_bytes()
        };
        let (first, _) = self.records.entry(key).or_insert((self.rows, digest));
        if *first != self.rows {
            self.duplicates += 1;
            if self.examples.len() < EXAMPLES {
                self.examples
                    .push(json!({"first":*first+1,"repeat":self.rows+1}));
            }
        }
        self.rows += 1;
        Ok(())
    }
}

async fn scan(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    selector: &index::Selector,
    keys: Arc<[String]>,
    cancel: &CancellationToken,
) -> Result<Scan, Problem> {
    let (key, data) = index::resolve_open(server, repo, selector, cancel).await?;
    let result = async {
        let Some(Status::Complete(
            Receipt::Ready { rows, .. }
            | Receipt::Columnar { rows, .. }
            | Receipt::Sharded { rows, .. },
        )) = index::observe(server, repo, &key).await?
        else {
            return Err(input("Prepare the selected split before reviewing it"));
        };
        if rows > MAX_ROWS {
            return Err(Problem::Budget);
        }
        let reader = sharded::Reader::new(
            server,
            principal,
            repo,
            &data,
            cancel,
            &server.dataset_indexes.projections,
            None,
        );
        let mut state = Scan::default();
        let mut cursor = None;
        for _ in 0..512 {
            if cancel.is_cancelled() {
                return Err(index::Error::Cancelled.into());
            }
            let query = sharded::Query {
                length: 1000,
                offset: cursor.is_none().then_some(state.rows),
                columns: None,
                cursor: cursor.take(),
            };
            let rows::Page::Ready {
                rows: page,
                next_offset,
                next_cursor,
            } = index::page(&reader, &key, rows::Selection::Rows, query).await?
            else {
                return Err(Problem::Busy);
            };
            let fields = keys.clone();
            let stop = cancel.clone();
            state = tokio::task::spawn_blocking(move || {
                for row in page {
                    if stop.is_cancelled() {
                        return Err(index::Error::Cancelled.into());
                    }
                    state.add(row, &fields)?;
                }
                Ok::<_, Problem>(state)
            })
            .await
            .map_err(index::Error::from)??;
            match (next_cursor, next_offset) {
                (Some(Some(token)), _) => cursor = Some(token),
                (None, Some(next)) if next == state.rows && next < rows => {}
                (None, None) | (Some(None), _) if state.rows == rows => return Ok(state),
                _ => return Err(index::Error::Invalid.into()),
            }
        }
        Err(Problem::Budget)
    }
    .await;
    data.operation.finish(Ok(())).await?;
    result
}

fn compare(base: Scan, mut head: Scan) -> Result<Value, Problem> {
    for (side, scan) in [("Base", &base), ("Head", &head)] {
        if let Some(pair) = scan.examples.first() {
            return Err(Problem::Conversion(format!(
                "{side} has duplicate keys on rows {} and {}",
                pair["first"], pair["repeat"]
            )));
        }
    }
    let mut examples = std::collections::BTreeMap::new();
    let mut modified = 0;
    let mut unchanged = 0;
    let mut removed = 0;
    for (key, (i, hash)) in base.records {
        let sample = match head.records.remove(&key) {
            Some((_, other)) if hash == other => {
                unchanged += 1;
                continue;
            }
            Some((j, _)) => {
                modified += 1;
                ("modified", Some(j + 1))
            }
            None => {
                removed += 1;
                ("removed", None)
            }
        };
        examples.insert(i + 1, sample);
        if examples.len() > EXAMPLES {
            examples.pop_last();
        }
    }
    // Hash table enumeration is randomized. Select examples by source position.

    let mut shown: Vec<_> = examples
        .into_iter()
        .take(EXAMPLES)
        .map(|(i, (kind, j))| json!({"kind":kind,"base":i,"head":j}))
        .collect();
    let added = head.records.len();
    let mut positions = std::collections::BTreeSet::new();
    for (j, _) in head.records.into_values() {
        positions.insert(j + 1);
        if positions.len() > EXAMPLES - shown.len() {
            positions.pop_last();
        }
    }
    shown.extend(positions.iter().map(|j| json!({"kind":"added","head":j})));
    Ok(
        json!({"counts":{"added":added,"removed":removed,"modified":modified,"unchanged":unchanged},"examples":shown,"base_rows":base.rows}),
    )
}

pub(super) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(req): Query<Request>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let keys: Vec<String> =
        serde_json::from_str(&req.keys).map_err(|_| input("Pass a JSON array of key fields"))?;
    if req.keys.len() > 4096
        || keys.len() > 16
        || keys.iter().collect::<HashSet<_>>().len() != keys.len()
        || (req.base.is_some() && keys.is_empty())
    {
        return Err(input("Use one to sixteen distinct fields for comparison"));
    }
    let _request = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Busy)?;
    let _permit = read_admission::acquire_dataset(&server)
        .await
        .map_err(|_| Problem::Busy)?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let keys: Arc<[String]> = keys.into();
    let work = async {
        app::membership(&server, &principal, &repo).await?;
        let mut selector = index::Selector {
            rev: req.rev.clone(),
            config: req.config,
            split: req.split,
        };
        let head = scan(&server, &repo, &principal, &selector, keys.clone(), &cancel).await?;
        let rows = head.rows;
        let result = if let Some(base) = &req.base {
            selector.rev = base.clone();
            let left = scan(&server, &repo, &principal, &selector, keys.clone(), &cancel).await?;
            tokio::task::spawn_blocking(move || compare(left, head))
                .await
                .map_err(index::Error::from)??
        } else {
            json!({"duplicates":head.duplicates,"examples":head.examples})
        };
        app::membership(&server, &principal, &repo).await?;
        Ok(no_store(Json(
            json!({"commit":req.rev,"base":req.base,"config":selector.config,"split":selector.split,"keys":keys.as_ref(),"rows":rows,"result":result}),
        )))
    };
    tokio::time::timeout(DEADLINE, work)
        .await
        .map_err(|_| Problem::Timeout)?
}
