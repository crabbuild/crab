//! Explicit, repository-scoped attachments and one append over a Git pin.
use axum::{
    extract::{DefaultBodyLimit, Request},
    routing::{post, put},
};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;
use crate::{
    api::contents,
    cells::{
        directory::IdentityKey,
        repository::lance::{Action, Change, Entry, Inspect, PART_BYTES, Plan, State as Stage},
    },
};

mod overlay;
pub(super) use overlay::Overlay;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/managed",
            post(reserve).layer(DefaultBodyLimit::max(32 << 10)),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/managed/{id}",
            get(status)
                .post(control)
                .layer(DefaultBodyLimit::max(32 << 10)),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/managed/{id}/parts/{part}",
            put(upload),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/managed/{id}/rows",
            post(rows).layer(DefaultBodyLimit::max(1024)),
        )
}

struct Access {
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<Repository>,
    id: Uuid,
}

impl Access {
    fn new(
        server: Arc<Server>,
        principal: Principal,
        (owner, name, id): (String, String, Uuid),
    ) -> Result<Self, Problem> {
        let repo = app::repository(&server, &principal, &(owner, name))?;
        Ok(Self {
            server,
            principal,
            repo,
            id,
        })
    }

    async fn actor(&self, reading: Option<&Entry>) -> Result<IdentityKey, Problem> {
        let current = app::membership(&self.server, &self.principal, &self.repo).await?;
        let identity = app::actor(&current.principal)?;
        let key = IdentityKey {
            issuer: identity.issuer,
            subject: identity.subject,
        };
        let allowed = current.principal.can_admin(self.repo.id)
            || (current.principal.can_read(self.repo.id)
                && reading.is_some_and(|entry| entry.readers.contains(&key)));
        tracing::info!(repository = %self.repo.id, request = %self.id, actor = %key.subject, read = reading.is_some(), allowed, "managed Lance authorization");
        if !allowed {
            return Err(app::Error::Forbidden.into());
        }
        Ok(key)
    }

    async fn inspect(&self) -> Result<(Entry, bool), Problem> {
        let cell = app::repository_cell(&self.server, &self.repo)?;
        let result = cell
            .client
            .query::<Inspect>(cell.target, None, (index::scope(&self.repo), self.id))
            .await
            .map_err(app::Error::Cell)?
            .output
            .ok_or(app::Error::NotFound)?;
        Ok(result)
    }

    async fn change(&self, action: Action) -> Result<Entry, Problem> {
        let actor = self.actor(None).await?;
        let cell = app::repository_cell(&self.server, &self.repo)?;
        let command = (index::scope(&self.repo), self.id, actor, action);
        Ok(cell
            .client
            .command::<Change>(cell.target, app::mutation_identity()?, command)
            .await
            .map_err(app::Error::Cell)?
            .output
            .ok_or(Problem::LanceConflict)?)
    }

    async fn owned(&self) -> Result<(Entry, bool), Problem> {
        let actor = self.actor(None).await?;
        let (entry, ready) = self.inspect().await?;
        if actor != entry.actor || index::scope(&self.repo) != entry.plan.scope {
            return Err(app::Error::RepositoryChanged.into());
        }
        Ok((entry, ready))
    }

    async fn readable(&self, commit: &str) -> Result<Entry, Problem> {
        let (entry, _) = self.inspect().await?;
        self.actor(Some(&entry)).await?;
        if index::scope(&self.repo) != entry.plan.scope
            || entry.commit.as_deref() != Some(commit)
            || !matches!(entry.state, Stage::Attached | Stage::Published)
        {
            return Err(app::Error::NotFound.into());
        }
        Ok(entry)
    }

    async fn scan(&self, plan: &Plan, scan: Scan<'_>) -> Result<(u64, Vec<u8>), Problem> {
        let cancel = self.server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        let selector = index::Selector {
            rev: plan.parent.clone(),
            config: plan.config.clone(),
            split: plan.split.clone(),
        };
        let _permit = self
            .server
            .dataset_requests
            .try_acquire()
            .map_err(|_| Problem::Capacity("request"))?;
        tokio::time::timeout(DEADLINE, async {
            let (key, data) =
                index::resolve_open(&self.server, &self.repo, &selector, &cancel).await?;
            let result = async {
                let mut table = data.lance(&key).cloned().ok_or(Problem::Capability)?;
                if table.table_version != plan.version.to_string() {
                    return Err(Problem::LanceConflict);
                }
                let timing = ReadTiming::default();
                let admission = rows::PageAdmission::new(&timing);
                admission.acquire(&self.server).await?;
                let projection = crate::api::artifact_content::ProjectionReuse::for_preparation();
                let reader = sharded::Reader::new(
                    &self.server,
                    &self.principal,
                    &self.repo,
                    &data,
                    &cancel,
                    &projection,
                    Some(&admission),
                );
                if matches!(scan, Scan::Schema) {
                    check_pin(&reader, &table, plan).await?;
                }
                if matches!(scan, Scan::Append(_) | Scan::Snapshot(..)) {
                    table.table_version = (plan.version + 1).to_string();
                }
                worker::scan(&reader, Some(&table), scan).await
            }
            .await;
            data.operation.finish(Ok(())).await?;
            result
        })
        .await
        .map_err(|_| Problem::Timeout)?
    }
}

async fn check_pin(
    reader: &sharded::Reader<'_>,
    table: &Declaration,
    plan: &Plan,
) -> Result<(), Problem> {
    let mut found = false;
    for name in [
        format!("{}.manifest", plan.version),
        format!("{:020}.manifest", u64::MAX - plan.version),
    ] {
        let path = format!("{}/_versions/{name}", table.path);
        if reader
            .data
            .snapshot
            .entry(&dataset_path(&path)?, &reader.data.operation)
            .await?
            .is_none()
        {
            continue;
        }
        let mut file = sharded::Source::open(reader.data, &path).await?;
        if found || file.size > 1 << 20 {
            return Err(Problem::LanceConflict);
        }
        let bytes = file.read(reader, 0..file.size).await?;
        if format!("{:x}", Sha256::digest(bytes)) != plan.manifest_sha256 {
            return Err(Problem::LanceConflict);
        }
        found = true;
    }
    if !found {
        return Err(Problem::LanceConflict);
    }
    Ok(())
}

async fn reserve(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Json(plan): Json<Plan>,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, (owner, name, plan.request_id))?;
    access.actor(None).await?;
    if plan.scope != index::scope(&access.repo) {
        return Err(app::Error::RepositoryChanged.into());
    }
    if !plan.valid() {
        return Err(input("Invalid Lance intent or part inventory"));
    }
    let version = (plan.version + 1).to_string();
    for path in plan.files.keys() {
        let transaction = path.strip_prefix("_transactions/").is_some_and(|name| {
            name.ends_with(".txn")
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        });
        if !transaction
            && (path.starts_with("_deletions/")
                || worker::relative(&format!("table/{path}"), &version).is_err())
        {
            return Err(input("Unexpected append dependency"));
        }
    }
    access.scan(&plan, Scan::Schema).await?;
    let entry = access.change(Action::Reserve(Box::new(plan))).await?;
    Ok(no_store(Json(entry)))
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String, Uuid)>,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, address)?;
    access.actor(None).await?;
    let (entry, reclaimable) = access.inspect().await?;
    Ok(no_store(Json(
        json!({"entry":entry, "reclaimable":reclaimable}),
    )))
}

async fn upload(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, part)): Path<(String, String, Uuid, usize)>,
    request: Request,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, (owner, name, id))?;
    let _slot = access
        .server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    let (entry, _) = access.owned().await?;
    let expected = entry.plan.parts().nth(part).ok_or(Problem::LanceConflict)?;
    if entry.state != Stage::Uploading {
        return Err(Problem::LanceConflict);
    }
    let body = tokio::time::timeout(
        DEADLINE,
        axum::body::to_bytes(request.into_body(), expected.bytes),
    )
    .await
    .map_err(|_| Problem::Timeout)?
    .map_err(|_| input("Unable to read bounded Lance part"))?;
    let body = overlay::verify(body, expected).await?;
    if entry.uploaded & (1 << part) == 0 {
        let path = access.repo.layout.repo_path(&entry.object(part));
        access
            .repo
            .store
            .put_if_absent_verified(&path, body)
            .await
            .map_err(Error::from)?;
    }
    let entry = access.change(Action::Uploaded(part)).await?;
    Ok(no_store(Json(json!({"uploaded":entry.uploaded}))))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Seal,
    Publish,
    Abort,
    Readers { readers: Vec<IdentityKey> },
    Reclaim { digest: String },
}

async fn control(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String, Uuid)>,
    Json(action): Json<Control>,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, address)?;
    let (entry, ready) = access.owned().await?;
    let next = match action {
        Control::Seal => {
            if entry.state == Stage::Sealed {
                return Ok(no_store(Json(entry)));
            }
            if entry.state != Stage::Uploading || !entry.complete() {
                return Err(Problem::LanceConflict);
            }
            let (_, bytes) = access.scan(&entry.plan, Scan::Append(&entry)).await?;
            let required: Vec<String> = serde_json::from_slice(&bytes).map_err(Error::from)?;
            if !required.iter().eq(entry.plan.files.keys()) {
                return Err(input("Expected exactly the dependencies of one append"));
            }
            Action::Seal
        }
        Control::Publish => {
            if entry.state == Stage::Published {
                return Ok(no_store(Json(entry)));
            }
            let entry = access.change(Action::Publish).await?;
            let result = contents::publish_snapshot(
                access.server.clone(),
                access.principal.clone(),
                access.repo.clone(),
                &entry,
            )
            .await;
            match result {
                Ok(commit) => Action::Receipt(commit),
                Err(error) => return Ok(no_store(error.into_response())),
            }
        }
        Control::Abort => Action::Abort,
        Control::Readers { readers } => Action::Readers(readers),
        Control::Reclaim { digest } => {
            // Only unreachable, pre-publication parts can pass this test.
            // Replays after interruption repeat the same bounded set of deletes.
            if !ready || digest != entry.digest {
                return Err(Problem::LanceConflict);
            }
            for index in 0..entry.plan.parts().count() {
                access.actor(None).await?;
                let path = access.repo.layout.repo_path(&entry.object(index));
                match access.repo.store.delete(&path).await {
                    Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {}
                    Err(error) => return Err(Error::from(error).into()),
                }
            }
            Action::Reclaim
        }
    };
    Ok(no_store(Json(access.change(next).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    commit: String,
    offset: u64,
    length: usize,
}

async fn rows(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String, Uuid)>,
    Json(page): Json<Page>,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, address)?;
    if page.offset >= 1 << 53 || !(1..=100).contains(&page.length) {
        return Err(input("Expected 1–100 rows and a valid offset"));
    }
    let entry = access.readable(&page.commit).await?;
    let scan = if entry.state == Stage::Attached {
        Scan::Page(page.offset, page.length, &[])
    } else {
        Scan::Snapshot(&entry, page.offset, page.length)
    };
    let (total, body) = access.scan(&entry.plan, scan).await?;
    let rows = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, Error> {
        let batch = decode(&body, page.length)?;
        if batch.num_rows() as u64 != total.saturating_sub(page.offset).min(page.length as u64) {
            return Err(Error::Invalid);
        }
        let mut writer = WriterBuilder::new()
            .with_explicit_nulls(true)
            .build::<_, JsonArray>(Vec::new());
        writer.write(&batch)?;
        writer.finish()?;
        Ok(serde_json::from_slice(&writer.into_inner())?)
    })
    .await
    .map_err(Error::from)??;
    // A queued reader can lose its explicit grant during decoding.
    access.readable(&page.commit).await?;
    Ok(no_store(Json(
        json!({"commit": page.commit, "rows":rows, "total":total}),
    )))
}
