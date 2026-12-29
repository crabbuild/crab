//! One bounded, request-private LanceDB transaction per file-command receipt.
use std::collections::BTreeMap;

use axum::extract::{DefaultBodyLimit, FromRequest, Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use uuid::Uuid;

use super::*;
use crate::api::contents;

pub(super) type Files = BTreeMap<String, Bytes>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    request_id: Uuid,
    scope: dataset_jobs::Scope,
    branch: String,
    parent: index::Selector,
    table_version: String,
    files: BTreeMap<String, String>,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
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
    let admission = read_admission::acquire_metadata(&server).map_err(|_| Problem::Busy)?;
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
        .map_err(|_| Problem::Busy)?;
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

async fn validate(
    reader: &sharded::Reader<'_>,
    key: &index::Key,
    update: Update,
) -> Result<contents::TableUpdate, Problem> {
    let data = reader.data;
    let mut table = data.lance(key).cloned().ok_or(Problem::Capability)?;
    if table.table_version != update.table_version {
        return Err(Problem::LanceConflict);
    }
    let version = table
        .table_version
        .parse::<u64>()
        .map_err(|_| Error::Invalid)?;
    table.table_version = (version + 1).to_string();
    table.validate()?;
    let mut staged = Files::new();
    let mut files = BTreeMap::new();
    let mut remaining = 4usize << 20;
    for (path, encoded) in update.files {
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
        let bytes = STANDARD
            .decode(&encoded)
            .map_err(|_| input("Invalid base64 Lance file"))?;
        if !(1..=900 * 1024).contains(&bytes.len()) {
            return Err(Problem::Budget);
        }
        remaining = remaining.checked_sub(bytes.len()).ok_or(Problem::Budget)?;
        staged.insert(name, Bytes::from(bytes));
        files.insert(format!("{}/{path}", table.path), encoded);
    }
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
