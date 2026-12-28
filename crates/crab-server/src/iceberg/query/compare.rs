//! Owner-local comparison indexes over foreground or retained background results.
use super::*;
use crate::iceberg::scan_plan::{DIFF_ROW_BYTES, DIFF_ROWS, InputKind};
use axum::{extract::Query, http::Method};
use serde_json::json;
use std::sync::{
    Mutex, OnceLock, Weak,
    atomic::{AtomicU8, AtomicU64, Ordering},
};

const DIFF_PAGE: usize = 25;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::iceberg) struct Start {
    #[serde(default)]
    background: bool,
    request_id: Uuid,
    namespace: Vec<String>,
    table: String,
    from: Version,
    to: Version,
    keys: Vec<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    commit: String,
    snapshot: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Spec {
    base: String,
    keys: Vec<i32>,
}

pub(in crate::iceberg) async fn start(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(start): Json<Start>,
) -> Result<Response, CatalogError> {
    if [&start.from.commit, &start.to.commit]
        .into_iter()
        .any(|rev| {
            rev.len() != 40
                || !rev
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        || !(1..=128).contains(&start.keys.len())
        || start
            .keys
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != start.keys.len()
    {
        return Err(CatalogError::BadRequest(
            "Select two pinned commits and distinct key columns.".into(),
        ));
    }
    let source = |alias: &str, snapshot| Source {
        alias: alias.into(),
        namespace: start.namespace.clone(),
        table: start.table.clone(),
        snapshot,
    };
    let request = Request {
        request_id: start.request_id,
        background: start.background,
        rev: start.to.commit,
        inputs: vec![
            source("before", start.from.snapshot),
            source("after", start.to.snapshot),
        ],
        sql: "COMPARE ROWS".into(),
    };
    let spec = Spec {
        base: start.from.commit,
        keys: start.keys,
    };
    submit(
        server,
        principal,
        address,
        request,
        Some(spec),
        super::Options::default(),
    )
    .await
}

// Weak slots cannot retain failed attempts or private results past expiry.
// At most four workers/results per replica, including in-flight deliveries.
#[derive(Default)]
pub(in crate::iceberg) struct Registry(Mutex<Vec<Weak<Session>>>);

pub(super) struct Session {
    owner: String,
    id: Uuid,
    spec: Spec,
    retained: Option<Uuid>,
    pub(super) stop: CancellationToken,
    stage: AtomicU8,
    bytes: AtomicU64,
    groups: AtomicU64,
    pages: OnceLock<Pages>,
}

impl Registry {
    pub(super) fn register(
        &self,
        server: &Server,
        owner: String,
        id: Uuid,
        spec: Spec,
        retained: Option<Uuid>,
    ) -> Result<Arc<Session>, CatalogError> {
        let mut slots = self.0.lock().map_err(|_| busy())?;
        slots.retain(|s| s.strong_count() > 0);
        if slots
            .iter()
            .filter_map(Weak::upgrade)
            .any(|s| s.id == id && s.owner == owner)
        {
            return Err(CatalogError::CommitFailed(
                "Comparison ID already in use.".into(),
            ));
        }
        if slots.len() >= 4 {
            return Err(CatalogError::Unavailable(
                "Comparison capacity is busy. Close an earlier comparison or retry shortly.".into(),
            ));
        }
        let session = Arc::new(Session {
            owner,
            id,
            spec,
            retained,
            stop: server.cancellation.child_token(),
            stage: AtomicU8::new(0),
            bytes: AtomicU64::new(0),
            groups: AtomicU64::new(0),
            pages: OnceLock::new(),
        });
        slots.push(Arc::downgrade(&session));
        Ok(session)
    }
}

impl Session {
    pub(super) fn transferred(&self, len: usize) {
        if len > 0 {
            self.groups.fetch_add(1, Ordering::Relaxed);
            self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        } else {
            // Each sorted stream requests one empty frame at EOF. Either
            // side may drain first, so both must finish before matching.
            self.stage.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) async fn run(
        &self,
        catalog: &Catalog,
        target: Pinned<'_>,
        request: &Request,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        lease: Attempt,
    ) -> Result<(String, String, Vec<u8>), CatalogError> {
        self.stage.store(1, Ordering::Relaxed);
        let timeout = || {
            CatalogError::Unavailable(
                "Comparison timed out. Choose smaller snapshots or retry.".into(),
            )
        };
        let base = tokio::select! {
            _ = cancel.cancelled() => Err(busy()),
            _ = tokio::time::sleep_until(deadline) => Err(timeout()),
            result = Pinned::at(catalog, &self.spec.base, request.background) => result,
        };
        let base = match base {
            Ok(base) => base,
            Err(error) => return target.finish(Err(error.into())).await,
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(busy().into()),
            _ = tokio::time::sleep_until(deadline) => Err(timeout().into()),
            error = scheduler::maintain(catalog,lease,true), if request.background => Err(error.into()),
            error = base.expired() => Err(error.into()),
            error = target.expired() => Err(error.into()),
            output = self.compare(catalog, &base, &target, request) => output,
        };
        // Both pin lifetimes cover the final worker read, including on error.
        let result = base.finish(result).await.map_err(Failure::from);
        target.finish(result).await
    }

    async fn compare(
        &self,
        catalog: &Catalog,
        base: &Pinned<'_>,
        target: &Pinned<'_>,
        request: &Request,
    ) -> Result<(String, String, Vec<u8>), Failure> {
        let commits = [base.commit(), target.commit()];
        if commits[0] != self.spec.base || commits[1] != request.rev {
            return Err(busy().into());
        }
        let mut worker = Worker::iceberg(&catalog.server).await?;
        let tables = request.tables()?;
        let left = base.bind(&tables[0].0, tables[0].1).await?;
        let right = target.bind(&tables[1].0, tables[1].1).await?;
        if left.identity()?.0 != right.identity()?.0 {
            return Err(CatalogError::BadRequest(
                "The table was replaced. Choose revisions with the same Iceberg table ID.".into(),
            )
            .into());
        }
        let keys = serde_json::to_string(&self.spec.keys).map_err(|_| busy())?;
        let kind = if request.background {
            InputKind::BackgroundCompare
        } else {
            InputKind::Compare
        };
        let statement = super::super::tree::canonical(&(keys, ["before", "after"], kind))?;
        let schemas = [left.schema_bytes()?, right.schema_bytes()?];
        let plans = worker.prepare(&statement, &schemas).await?;
        super::authorize_inputs(catalog, std::slice::from_ref(&left)).await?;
        let mut inputs = [
            base.scan(left, &plans[0], None).await?,
            target.scan(right, &plans[1], None).await?,
        ];
        if request.background {
            for input in &inputs {
                input.scan.comparison_limit();
            }
        }
        self.stage.store(2, Ordering::Relaxed);
        let bytes = worker
            .execute_with_progress(catalog, &mut inputs, Operation::Execute, Some(self))
            .await?;
        if bytes.as_slice() == b"limit" {
            return Err(CatalogError::BadRequest("Changes exceed 250,000 rows, 16 MiB total or 64 KiB per change. Choose closer revisions.".into()).into());
        }
        if bytes.as_slice() == b"key" {
            return Err(CatalogError::BadRequest(
                "Select a unique, non-null key with matching types in both versions.".into(),
            )
            .into());
        }
        let bindings = inputs
            .into_iter()
            .enumerate()
            .map(|(i, input)| {
                json!({
                    "alias": request.inputs[i].alias,
                    "commit": commits[i],
                    "uuid": input.table,
                    "schema": input.schema,
                    "snapshot": input.snapshot.map(|s|s.to_string()),
                    "scan": input.scan.metrics()
                })
            })
            .collect::<Vec<_>>();
        let inputs = serde_json::to_string(&bindings).map_err(|_| busy())?;
        Ok((target.commit(), inputs, bytes))
    }

    pub(super) fn publish(
        self: Arc<Self>,
        server: &Server,
        bytes: Vec<u8>,
    ) -> Result<Response, CatalogError> {
        if self.stop.is_cancelled() {
            return Err(busy());
        }
        let pages = Pages::index(bytes)?;
        let counts = json!({"Added":pages.offsets[0].len(),"Removed":pages.offsets[1].len(),
            "Modified":pages.offsets[2].len(),"Unchanged":pages.unchanged});
        let response =
            reply(json!({"id":self.id,"counts":counts,"bytes":self.bytes.load(Ordering::Relaxed)}));
        self.pages.set(pages).map_err(|_| busy())?;
        server.receives.spawn(async move {
            tokio::select! {
                ()=self.stop.cancelled()=>{},
                ()=tokio::time::sleep(Duration::from_secs(300))=>self.stop.cancel(),
            }
            drop(self);
        });
        Ok(response)
    }
}

struct Pages {
    data: Vec<u8>,
    offsets: [Vec<u32>; 4],
    unchanged: u64,
}

impl Pages {
    // Each line is a JSON tuple [kind, key, cells]. One compact offset for
    // the category and one for all changes avoid copying row values.
    fn index(data: Vec<u8>) -> Result<Self, CatalogError> {
        let mut offsets: [Vec<u32>; 4] = Default::default();
        let mut start = 0;
        for line in data.split_inclusive(|b| *b == b'\n') {
            if line.last() != Some(&b'\n') {
                break;
            }
            let [b'[', kind @ b'0'..=b'2', b',', ..] = line else {
                return Err(busy());
            };
            if line.len() > DIFF_ROW_BYTES + 1 || offsets[3].len() >= DIFF_ROWS {
                return Err(busy());
            }
            offsets[usize::from(*kind - b'0')].push(start as u32);
            offsets[3].push(start as u32);
            start += line.len();
        }
        let unchanged = std::str::from_utf8(&data[start..])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(busy)?;
        Ok(Self {
            data,
            offsets,
            unchanged,
        })
    }

    fn page(
        &self,
        page: usize,
        filter: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, CatalogError> {
        let category = match filter {
            Some("Added") => 0,
            Some("Removed") => 1,
            Some("Modified") => 2,
            None => 3,
            _ => return Err(CatalogError::BadRequest("Unknown change filter.".into())),
        };
        let start = page.saturating_mul(DIFF_PAGE);
        let rows = self.offsets[category]
            .get(start..)
            .filter(|rows| !rows.is_empty() || page == 0)
            .ok_or_else(|| CatalogError::BadRequest("Comparison page out of range.".into()))?;
        rows.iter()
            .take(DIFF_PAGE)
            .map(|&offset| {
                let line = self.data[offset as usize..]
                    .split(|b| *b == b'\n')
                    .next()
                    .ok_or_else(busy)?;
                serde_json::from_slice(line).map_err(|_| busy())
            })
            .collect()
    }
}

fn reply(value: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::iceberg) struct Selection {
    id: Uuid,
    page: Option<usize>,
    filter: Option<String>,
    run: Option<Uuid>,
    #[serde(default)]
    download: bool,
}

pub(in crate::iceberg) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    method: Method,
    Query(selection): Query<Selection>,
) -> Result<Response, CatalogError> {
    let _ticket = server.iceberg.admit()?;
    let repo = app::repository(&server, &principal, &address).map_err(super::super::app_failure)?;
    let permit = read_admission::acquire_history(&server)
        .await
        .map_err(|_| busy())?;
    let principal = access::require(&server, &repo, &principal).await?;
    let actor = app::actor(&principal).map_err(super::super::app_failure)?;
    let owner = history::owner(&repo, &actor)?;
    let cached = server
        .iceberg
        .comparisons
        .0
        .lock()
        .map_err(|_| busy())?
        .iter()
        .filter_map(Weak::upgrade)
        .find(|s| {
            s.id == selection.id
                && s.owner == owner
                && !s.stop.is_cancelled()
                && (s.retained == selection.run
                    || (method == Method::DELETE && selection.run.is_none()))
        });
    let missing = || CatalogError::NotFound("This comparison expired. Run it again.".into());
    let mut retained = None;
    let session = if let Some(run) = selection.run {
        // A retained index must never outlive deletion or rollover. Check
        // the caller's receipt even when the page is already in memory.
        use crate::cells::repository::iceberg_history::{History, State as RunState};
        let (runs, ipc) =
            super::read::<History>(&server, &repo, (owner.clone(), Some(run), false)).await?;
        let entry = runs
            .first()
            .filter(|r| r.request_id == selection.id && r.comparison.is_some())
            .ok_or_else(missing)?;
        if method != Method::DELETE {
            history::check_result(entry)?;
            retained = Some(entry.clone());
        }
        if method != Method::DELETE && entry.state != RunState::Completed {
            if entry.state != RunState::Running {
                let message = match entry.state {
                    RunState::Cancelled => "Comparison cancelled.",
                    RunState::Interrupted => {
                        "Comparison interrupted. Run it again with the same revisions."
                    }
                    _ => {
                        "Comparison failed. Check that keys are unique and non-null and that the inputs fit the scan limits."
                    }
                };
                return Err(CatalogError::BadRequest(message.into()));
            }
            if cached.is_none() {
                return Ok(reply(
                    json!({"id":selection.id,"stage":"queued","bytes":0,"groups":0}),
                ));
            }
        }
        match cached {
            Some(session) => session,
            None if method == Method::DELETE => return Err(missing()),
            None => {
                let (spec, _): (Spec, Request) =
                    serde_json::from_str(entry.comparison.as_deref().ok_or_else(missing)?)
                        .map_err(|_| busy())?;
                let session = server.iceberg.comparisons.register(
                    &server,
                    owner.clone(),
                    selection.id,
                    spec,
                    Some(run),
                )?;
                let data = history::load(&server, &repo, &owner, entry, ipc).await?;
                let bytes = entry
                    .inputs
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(s).ok())
                    .map(|v| {
                        v.iter()
                            .filter_map(|i| i["scan"]["read_bytes"].as_u64())
                            .sum()
                    })
                    .unwrap_or_default();
                session.bytes.store(bytes, Ordering::Relaxed);
                let _ = session.clone().publish(&server, data)?;
                session
            }
        }
    } else {
        cached.ok_or_else(missing)?
    };
    if method == Method::DELETE {
        session.stop.cancel();
        return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
    }
    let response = if selection.download {
        let pages = session.pages.get().ok_or_else(busy)?;
        let end = pages
            .data
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::CONTENT_TYPE, "application/x-ndjson"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=changes.ndjson",
                ),
            ],
            pages.data[..end].to_vec(),
        )
            .into_response()
    } else if let Some(index) = selection.page {
        let pages = session.pages.get().ok_or_else(busy)?;
        let rows = pages.page(index, selection.filter.as_deref())?;
        reply(json!({"id":session.id,"page":index,"rows":rows}))
    } else if let Some(pages) = session.pages.get() {
        let counts = json!({"Added":pages.offsets[0].len(),"Removed":pages.offsets[1].len(),"Modified":pages.offsets[2].len(),"Unchanged":pages.unchanged});
        reply(
            json!({"id":session.id,"counts":counts,"bytes":session.bytes.load(Ordering::Relaxed)}),
        )
    } else {
        let stage = match session.stage.load(Ordering::Relaxed) {
            0 => "queued",
            1 => "planning",
            2 | 3 => "reading",
            _ => "matching",
        };
        reply(
            json!({"id":session.id,"stage":stage,"bytes":session.bytes.load(Ordering::Relaxed),"groups":session.groups.load(Ordering::Relaxed)}),
        )
    };
    authorize(&Catalog {
        server: server.clone(),
        repository: repo,
        principal,
        reference: String::new(),
    })
    .await?;
    if let Some(entry) = retained {
        history::check_result(&entry)?;
    }
    if session.stop.is_cancelled() {
        return Err(busy());
    }
    Ok(read_admission::retain(response, permit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_by_change_type_without_losing_key_order() {
        let mut lines = (0..53)
            .map(|i| format!("[{},[{}],[]]\n", i % 2, i))
            .collect::<String>();
        lines.push_str("900000");
        let result = Pages::index(lines.into_bytes()).unwrap();
        assert_eq!(result.unchanged, 900000);
        assert_eq!(
            result.page(1, Some("Removed")).unwrap(),
            [json!([1, [51], []])]
        );
        assert_eq!(result.page(2, None).unwrap().len(), 3);
        assert!(result.page(usize::MAX, None).is_err());
    }

    #[test]
    fn rejects_truncated_comparisons() {
        assert!(Pages::index(b"[0,[1],[]]\n".to_vec()).is_err());
    }
}
