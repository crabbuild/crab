//! One bounded, request-private LanceDB transaction per file-command receipt.
use std::collections::BTreeMap;

use axum::{
    extract::{DefaultBodyLimit, FromRequest, Request},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use uuid::Uuid;

use super::*;
use crate::api::contents::{self, TableFile};

pub(super) type Files = BTreeMap<String, Staged>;

#[expect(clippy::large_enum_variant, reason = "one value per file of a commit")]
pub(in crate::api::datasets) enum Staged {
    Inline(Bytes),
    Lfs {
        size: u64,
        ranges: crab_lfs::object_store::VerifiedRanges,
    },
}

impl Staged {
    pub(super) fn size(&self) -> u64 {
        match self {
            Self::Inline(bytes) => bytes.len() as u64,
            Self::Lfs { size, .. } => *size,
        }
    }

    pub(super) async fn read(&self, start: u64, end: u64) -> Result<Bytes, Problem> {
        if start >= end || end > self.size() {
            return Err(Error::Invalid.into());
        }
        match self {
            Self::Inline(bytes) => Ok(bytes.slice(start as usize..end as usize)),
            Self::Lfs { ranges, .. } => Ok(ranges.read(start..end).await.map_err(Error::from)?),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    request_id: Uuid,
    scope: dataset_jobs::Scope,
    branch: String,
    parent: index::Selector,
    table_version: String,
    files: BTreeMap<String, TableFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    parent: index::Selector,
    branch: String,
    table_version: String,
    changes: Vec<Value>,
}

#[derive(Deserialize)]
struct Draft {
    files: BTreeMap<String, String>,
    diff: Vec<Value>,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/preview",
            post(preview).layer(DefaultBodyLimit::max(4 << 20)),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/commit",
            get(prepare)
                .post(commit)
                .layer(DefaultBodyLimit::max(6 << 20)),
        )
}

async fn writer(
    server: &Server,
    principal: &Principal,
    address: &(String, String),
) -> Result<Arc<Repository>, Problem> {
    let repo = app::repository(server, principal, address)?;
    if !app::membership(server, principal, &repo)
        .await?
        .principal
        .can_write(repo.id)
    {
        return Err(app::Error::Forbidden.into());
    }
    Ok(repo)
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selector): Query<index::Selector>,
) -> Result<Response, Problem> {
    let repo = writer(&server, &principal, &address).await?;
    let admission =
        read_admission::acquire_metadata(&server).map_err(|_| Problem::Capacity("metadata"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let (key, data) = tokio::time::timeout(
        DEADLINE,
        index::resolve_open(&server, &repo, &selector, &cancel),
    )
    .await
    .map_err(|_| Problem::Timeout)??;
    let table = data.lance(&key).cloned();
    data.operation.finish(Ok(())).await?;
    let table = table.ok_or(Problem::Capability)?;
    let response = json!({"scope":index::scope(&repo), "table":table});
    Ok(read_admission::retain(no_store(Json(response)), admission))
}

async fn preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    request: Request,
) -> Result<Response, Problem> {
    let repo = writer(&server, &principal, &address).await?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    tokio::time::timeout(DEADLINE, async {
        let Json(edit) = Json::<Edit>::from_request(request, &server)
            .await
            .map_err(app::Error::from)?;
        if !(1..=100).contains(&edit.changes.len())
            || !edit.branch.starts_with("refs/heads/")
            || crab_git::validate_push_refname(&edit.branch).is_err()
        {
            return Err(input("Choose a branch and 1–100 row changes"));
        }
        let (key, data) = index::resolve_open(&server, &repo, &edit.parent, &cancel).await?;
        let result = async {
            let table = data.lance(&key).ok_or(Problem::Capability)?;
            check_parent(&data, table, &edit.table_version).await?;
            let changes = serde_json::to_vec(&edit.changes).map_err(Error::from)?;
            let (_, bytes) = run(
                &server,
                &principal,
                &repo,
                &data,
                table,
                &cancel,
                Scan::Edit(&changes),
            )
            .await?;
            let draft: Draft = serde_json::from_slice(&bytes).map_err(Error::from)?;
            if draft.diff.len() != edit.changes.len() || !(2..=64).contains(&draft.files.len()) {
                return Err(Error::Invalid.into());
            }
            // Return the frozen delta. Re-running Lance at publish time would mint
            // different fragment names and break recovery after a lost response.
            Ok(no_store(Json(json!({
                "diff":draft.diff,
                "proposal":{
                    "scope":index::scope(&repo), "request_id":Uuid::now_v7(),
                    "branch":edit.branch, "table_version":edit.table_version,
                    "parent":{"rev":key.commit.to_string(),"config":key.config,"split":key.split},
                    "files":draft.files,
                }
            }))))
        }
        .await;
        data.operation.finish(Ok(())).await?;
        result
    })
    .await
    .map_err(|_| Problem::Timeout)?
}

async fn commit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    request: Request,
) -> Result<Response, Problem> {
    let repo = writer(&server, &principal, &address).await?;
    let _permit = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let proposal = tokio::time::timeout(DEADLINE, async {
        let Json(update) = Json::<Update>::from_request(request, &server)
            .await
            .map_err(app::Error::from)?;
        if update.scope != index::scope(&repo) {
            return Err(app::Error::RepositoryChanged.into());
        }
        if update.request_id.is_nil()
            || !update.branch.starts_with("refs/heads/")
            || crab_git::validate_push_refname(&update.branch).is_err()
            || !(2..=64).contains(&update.files.len())
        {
            return Err(input(
                "Expected a branch, request UUID and one bounded Lance transaction",
            ));
        }
        let (key, data) = index::resolve_open(&server, &repo, &update.parent, &cancel).await?;
        let projection = crate::api::artifact_content::ProjectionReuse::for_preparation();
        let reader = sharded::Reader::new(
            &server,
            &principal,
            &repo,
            &data,
            &cancel,
            &projection,
            None,
        );
        let result = validate(&reader, &key, update).await;
        data.operation.finish(Ok(())).await?;
        result
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    // The file publisher rechecks the actor, ownership and ref under its normal
    // leases. Dropping a validation request leaves no durable staging objects.
    drop(_permit);
    Ok(no_store(
        contents::publish_table(server, principal, repo, proposal).await,
    ))
}

async fn check_parent(data: &Dataset, table: &Declaration, expected: &str) -> Result<u64, Problem> {
    if table.table_version != expected {
        return Err(Problem::LanceConflict);
    }
    let version = table
        .table_version
        .parse::<u64>()
        .map_err(|_| Error::Invalid)?;
    // A different manifest naming scheme at the same version could otherwise
    // win the reader's first probe and hide the new commit's actual contents.
    for name in [
        format!("{}.manifest", version + 1),
        format!("{:020}.manifest", u64::MAX - version - 1),
    ] {
        let path = dataset_path(&format!("{}/_versions/{name}", table.path))?;
        if data.snapshot.entry(&path, &data.operation).await?.is_some() {
            return Err(Problem::LanceConflict);
        }
    }
    Ok(version)
}

async fn validate(
    reader: &sharded::Reader<'_>,
    key: &index::Key,
    update: Update,
) -> Result<contents::TableUpdate, Problem> {
    let data = reader.data;
    let mut table = data.lance(key).cloned().ok_or(Problem::Capability)?;
    let version = check_parent(data, &table, &update.table_version).await?;
    table.table_version = (version + 1).to_string();
    table.validate()?;
    let mut staged = Files::new();
    let mut files = BTreeMap::new();
    let mut remaining = 4usize << 20;
    let mut lfs_budget = 1u64 << 30;
    for (path, file) in update.files {
        let name = format!("table/{path}");
        let transaction = path.strip_prefix("_transactions/").is_some_and(|file| {
            file.ends_with(".txn")
                && file
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        });
        if path.len() > 240
            || (!transaction && worker::relative(&name, &table.table_version).is_err())
        {
            return Err(input("Unexpected path in Lance transaction"));
        }
        let source = match &file {
            TableFile::Inline(encoded) => {
                let bytes = STANDARD
                    .decode(encoded)
                    .map_err(|_| input("Invalid base64 Lance file"))?;
                if !(1..=900 * 1024).contains(&bytes.len()) {
                    return Err(Problem::Budget);
                }
                remaining = remaining.checked_sub(bytes.len()).ok_or(Problem::Budget)?;
                Staged::Inline(Bytes::from(bytes))
            }
            TableFile::Lfs(object) => {
                if !path.starts_with("data/") {
                    return Err(input(
                        "Only Lance data fragments can use staged LFS objects",
                    ));
                }
                let repo = reader.repo;
                let pointer = object
                    .pointer(&repo.store)
                    .map_err(|_| input("Invalid staged Lance fragment"))?;
                lfs_budget = lfs_budget
                    .checked_sub(pointer.size)
                    .ok_or(Problem::Budget)?;
                // Bind each read to the verified upload in this repository. Publication
                // separately proves all LFS dependencies under the Git write fence.
                let store = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
                let ranges = store
                    .verified_ranges(&pointer.oid, pointer.size)
                    .await
                    .map_err(Error::from)?
                    .ok_or_else(|| input("Upload the verified Lance fragment before publishing"))?;
                Staged::Lfs {
                    size: pointer.size,
                    ranges,
                }
            }
        };
        staged.insert(name, source);
        files.insert(format!("{}/{path}", table.path), file);
    }
    let (_, body) = worker::scan(reader, Some(&table), Scan::Validate(&staged)).await?;
    let required: Vec<String> = serde_json::from_slice(&body).map_err(Error::from)?;
    if !required
        .iter()
        .map(|s| format!("table/{s}"))
        .eq(staged.keys().cloned())
    {
        return Err(input(
            "Expected exactly the files introduced by this Lance transaction",
        ));
    }
    let meta = data
        .snapshot
        .blob_metadata(&dataset_path(MANIFEST)?, &data.operation)
        .await?;
    let raw = data.operation.read_object(meta.oid).await?;
    let mut doc: Value = serde_json::from_slice(&raw.data).map_err(Error::from)?;
    let (config, split) = data
        .manifest
        .configurations
        .iter()
        .enumerate()
        .find_map(|(i, config)| {
            if config.name != key.config {
                return None;
            }
            config
                .splits
                .iter()
                .position(|split| split.name == key.split)
                .map(|j| (i, j))
        })
        .ok_or(Error::Invalid)?;
    doc["configurations"][config]["splits"][split]["table_version"] = json!(table.table_version);
    let content = serde_json::to_string(&doc).map_err(Error::from)?;
    if content.len() > remaining || content.len() > representation::MAX_INLINE_TEXT_BYTES {
        return Err(Problem::Budget);
    }
    Ok(contents::TableUpdate {
        request_id: update.request_id,
        branch: update.branch,
        expected_head: key.commit.to_string(),
        manifest: (MANIFEST.to_owned(), meta.oid, content),
        files,
    })
}
