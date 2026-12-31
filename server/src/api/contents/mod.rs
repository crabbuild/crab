use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{post, put},
};
use base64::Engine;
use crab_remote::objects::object_id;
use gix_hash::ObjectId;
use gix_object::Kind;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    app,
    auth::Principal,
    cells::repository::{file_commands as commands, lance},
    git::objects::commit_bytes_from_signature,
    git::receive::{self, ReceiveError},
    server::Server,
};

mod build;
mod validation;
use build::{BuildOutcome, build_commit, finish_build};
use validation::{
    FileEdit, parse_oid, publication_branch, validate_branch, validate_input, validate_upload,
    visibility_base,
};

const MAX_PATH_BYTES: usize = 1024;
const MAX_CONTENT_BYTES: usize = 900 * 1024;
const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 1_000;
const MAX_MESSAGE_CHARS: usize = 256;

pub(crate) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/contents",
            post(create)
                .patch(update)
                .delete(remove)
                .layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route("/api/repos/{owner}/{name}/uploads/lfs", put(upload_lfs))
        .route(
            "/api/repos/{owner}/{name}/uploads",
            // Allow 4 MiB of base64-encoded input plus 1,000 hex paths and metadata.
            post(upload).layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInput {
    request_id: uuid::Uuid,
    branch: String,
    expected_head: String,
    #[serde(default)]
    new_branch: Option<String>,
    path_hex: String,
    content: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateInput {
    request_id: uuid::Uuid,
    branch: String,
    expected_head: String,
    #[serde(default)]
    new_branch: Option<String>,
    expected_blob: String,
    path_hex: String,
    content: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteInput {
    request_id: uuid::Uuid,
    branch: String,
    expected_head: String,
    #[serde(default)]
    new_branch: Option<String>,
    expected_blob: String,
    path_hex: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UploadInput {
    pub(super) request_id: uuid::Uuid,
    pub(super) branch: String,
    pub(super) expected_head: String,
    #[serde(default)]
    pub(super) new_branch: Option<String>,
    pub(super) files: Vec<UploadFileInput>,
    pub(super) message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UploadFileInput {
    pub(super) path_hex: String,
    pub(super) content_base64: Option<String>,
    pub(super) lfs: Option<LfsInput>,
    pub(super) content: Option<String>,
    pub(super) expected_blob: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LfsInput {
    sha256: String,
    size: u64,
}

impl LfsInput {
    pub(super) fn pointer(
        &self,
        store: &crab_storage::Store,
    ) -> Result<crab_git::LfsPointer, Error> {
        if self.size == 0 {
            return Err(Error::Input("Empty files must use inline content"));
        }
        if self.sha256.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(Error::Input("Enter a lowercase SHA-256 object ID"));
        }
        crate::git::lfs::pointer(&self.sha256, self.size, store).map_err(|error| match error {
            crate::git::lfs::Error::TooLarge => {
                Error::Input("LFS file exceeds the storage provider's object limit")
            }
            _ => Error::Input("Enter a lowercase SHA-256 object ID"),
        })
    }
}

enum ChangeInput {
    Create(CreateInput),
    Update(UpdateInput),
    Delete(DeleteInput),
    Upload(UploadInput),
}

impl ChangeInput {
    fn request_id(&self) -> uuid::Uuid {
        match self {
            Self::Create(i) => i.request_id,
            Self::Update(i) => i.request_id,
            Self::Delete(i) => i.request_id,
            Self::Upload(i) => i.request_id,
        }
    }

    fn kind(&self) -> commands::Kind {
        match self {
            Self::Create(_) => commands::Kind::Create,
            Self::Update(_) => commands::Kind::Update,
            Self::Delete(_) => commands::Kind::Delete,
            Self::Upload(_) => commands::Kind::Upload,
        }
    }

    fn branch(&self) -> &str {
        match self {
            Self::Create(input) => &input.branch,
            Self::Update(input) => &input.branch,
            Self::Delete(input) => &input.branch,
            Self::Upload(input) => &input.branch,
        }
    }

    fn expected_head(&self) -> &str {
        match self {
            Self::Create(input) => &input.expected_head,
            Self::Update(input) => &input.expected_head,
            Self::Delete(input) => &input.expected_head,
            Self::Upload(input) => &input.expected_head,
        }
    }

    fn new_branch(&self) -> Option<&str> {
        match self {
            Self::Create(input) => input.new_branch.as_deref(),
            Self::Update(input) => input.new_branch.as_deref(),
            Self::Delete(input) => input.new_branch.as_deref(),
            Self::Upload(input) => input.new_branch.as_deref(),
        }
    }

    fn expected_blob(&self) -> Option<&str> {
        match self {
            Self::Create(_) | Self::Upload(_) => None,
            Self::Update(input) => Some(&input.expected_blob),
            Self::Delete(input) => Some(&input.expected_blob),
        }
    }

    fn path_hex(&self) -> &str {
        match self {
            Self::Create(input) => &input.path_hex,
            Self::Update(input) => &input.path_hex,
            Self::Delete(input) => &input.path_hex,
            Self::Upload(_) => "",
        }
    }

    fn content(&self) -> Option<&str> {
        match self {
            Self::Create(input) => Some(&input.content),
            Self::Update(input) => Some(&input.content),
            Self::Delete(_) | Self::Upload(_) => None,
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Create(input) => &input.message,
            Self::Update(input) => &input.message,
            Self::Delete(input) => &input.message,
            Self::Upload(input) => &input.message,
        }
    }

    const fn status(&self) -> StatusCode {
        match self {
            Self::Create(_) | Self::Upload(_) => StatusCode::CREATED,
            Self::Update(_) | Self::Delete(_) => StatusCode::OK,
        }
    }
}

#[derive(Serialize)]
struct ChangeOutput {
    request_id: uuid::Uuid,
    repository_id: uuid::Uuid,
    branch: String,
    commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths_hex: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("{0}")]
    Input(&'static str),
    #[error("The original file command is awaiting publication proof")]
    Uncertain(#[source] Option<Box<ReceiveError>>),
    #[error("Prepare file-command recovery before changing files")]
    Preparation,
    #[error("The request UUID belongs to a different file command")]
    RequestConflict,
    #[error("Write access is required to change files")]
    Permission,
    #[error("The branch changed; reload before committing")]
    Conflict,
    #[error("A branch with this name already exists or conflicts with another branch")]
    BranchExists,
    #[error("A file or directory already exists at this path")]
    Exists,
    #[error("The file no longer exists")]
    Missing,
    #[error("The file changed; reload before committing")]
    FileChanged,
    #[error("Only regular files can be changed in the browser")]
    Unsupported,
    #[error("The file content is unchanged")]
    Unchanged,
    #[error("A path component is not a directory")]
    NotDirectory,
    #[error("Repository read failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("System clock precedes the Unix epoch")]
    Clock(#[from] std::time::SystemTimeError),
    #[error("Git object construction failed")]
    Build(#[source] Box<crab_remote::objects::Error>),
    #[error("Repository publication failed")]
    Receive(#[source] Box<ReceiveError>),
    #[error("Repository request failed")]
    App(#[from] app::Error),
    #[error("Repository service failed")]
    Service(#[from] crate::Error),
    #[error("Invalid request body")]
    Body(#[from] JsonRejection),
}

impl From<ReceiveError> for Error {
    fn from(error: ReceiveError) -> Self {
        Self::Receive(Box::new(error))
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        if let Self::Receive(error) = &self
            && let Some((status, message)) = error.staging_status()
        {
            if status.is_server_error() {
                tracing::error!(error = ?self, "browser file publication failed");
            }
            return (
                status,
                Json(json!({"error":{"code":"staging","message":message}})),
            )
                .into_response();
        }
        if let Self::Receive(error) = &self
            && let ReceiveError::RefRule(message) = error.as_ref()
        {
            return crate::app::Error::RefRule(message).into_response();
        }
        let (status, code, message) = match &self {
            Self::Input(message) => (StatusCode::BAD_REQUEST, "invalid_request", *message),
            Self::Body(error) => (
                error.status(),
                "invalid_request",
                "Refresh this page before sending files. File commands require a valid request UUID and complete original input.",
            ),
            Self::Uncertain(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "publication_uncertain",
                "The original command may have committed. Keep this recovery record and retry the original request; do not create a replacement command.",
            ),
            Self::Preparation => (
                StatusCode::SERVICE_UNAVAILABLE,
                "preparation_required",
                "File-command recovery needs operator preparation. Keep the original request and retry after preparation.",
            ),
            Self::RequestConflict => (
                StatusCode::CONFLICT,
                "request_conflict",
                "The request UUID belongs to another file command. Keep the original recovery record.",
            ),
            Self::App(app::Error::NotFound) => (
                StatusCode::NOT_FOUND,
                "repository_not_found",
                "Repository not found",
            ),
            Self::App(app::Error::Invalid(message)) => {
                (StatusCode::BAD_REQUEST, "invalid_request", *message)
            }
            Self::Permission => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "Write access is required to change files",
            ),
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Forbidden) => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "Write access is required to change files",
            ),
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Protected) => (
                StatusCode::FORBIDDEN,
                "protected_branch",
                "Protected branch requires a pull request",
            ),
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Archived) => (
                StatusCode::FORBIDDEN,
                "repository_archived",
                "This repository is archived and read-only",
            ),
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Locked) => (
                StatusCode::CONFLICT,
                "path_locked",
                "This path is locked by another user",
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "conflict",
                "The branch changed; reload before committing",
            ),
            Self::BranchExists => (
                StatusCode::CONFLICT,
                "branch_exists",
                "A branch with this name already exists or conflicts with another branch",
            ),
            Self::Receive(error)
                if matches!(
                    error.as_ref(),
                    ReceiveError::Request(_) | ReceiveError::BranchChanged
                ) =>
            {
                (
                    StatusCode::CONFLICT,
                    "conflict",
                    "The branch changed; reload before committing",
                )
            }
            Self::Receive(error)
                if matches!(
                    error.as_ref(),
                    ReceiveError::Graph(
                        crab_git::receive_plan::ReceivePlanError::Stale { .. }
                            | crab_git::receive_plan::ReceivePlanError::NonFastForward { .. },
                    ) | ReceiveError::Write(crab_write::WriteError::RefChanged { .. })
                ) =>
            {
                (
                    StatusCode::CONFLICT,
                    "conflict",
                    "The branch changed; reload before committing",
                )
            }
            Self::Receive(error)
                if matches!(
                    error.as_ref(),
                    ReceiveError::Graph(crab_git::receive_plan::ReceivePlanError::Namespace(_))
                        | ReceiveError::Write(crab_write::WriteError::Namespace(_))
                ) =>
            {
                (
                    StatusCode::CONFLICT,
                    "branch_exists",
                    "A branch with this name already exists or conflicts with another branch",
                )
            }
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Graph(_)) => (
                StatusCode::BAD_REQUEST,
                "invalid_path",
                "The file path cannot be committed",
            ),
            Self::Exists => (
                StatusCode::CONFLICT,
                "path_exists",
                "A file or directory already exists at this path",
            ),
            Self::Missing => (
                StatusCode::NOT_FOUND,
                "path_not_found",
                "The file no longer exists",
            ),
            Self::FileChanged => (
                StatusCode::CONFLICT,
                "file_changed",
                "The file changed; reload before committing",
            ),
            Self::Unsupported => (
                StatusCode::BAD_REQUEST,
                "unsupported_file",
                "Only regular files can be changed in the browser",
            ),
            Self::Unchanged => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unchanged",
                "The file content is unchanged",
            ),
            Self::NotDirectory => (
                StatusCode::CONFLICT,
                "not_directory",
                "A path component is not a directory",
            ),
            Self::Receive(error)
                if matches!(error.as_ref(), ReceiveError::Dependency(proof)
                if matches!(proof.as_ref(), crab_read::dependency_proof::DependencyProofError::Lfs {
                    source: crab_lfs::LfsError::ObjectMissing { .. } | crab_lfs::LfsError::ObjectCorrupt { .. }, ..
                })) =>
            {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_lfs_object",
                    "An LFS object is missing or differs from its declared size or SHA-256. Retry the original upload.",
                )
            }
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::Busy) => (
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "Git writes are busy; retry shortly",
            ),
            Self::Receive(error) if matches!(error.as_ref(), ReceiveError::ActionsQueueFull) => (
                StatusCode::TOO_MANY_REQUESTS,
                "workflow_queue_full",
                receive::ACTIONS_QUEUE_FULL,
            ),
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                "publication_failed",
                "The file command could not be confirmed. Keep its original recovery record and retry that exact command",
            ),
        };
        if status.is_server_error() {
            tracing::error!(error = ?self, "browser file publication failed");
        }
        (
            status,
            Json(json!({"error":{"code":code,"message":message}})),
        )
            .into_response()
    }
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    input: std::result::Result<Json<CreateInput>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let Json(input) = input?;
    change(server, principal, owner, name, ChangeInput::Create(input)).await
}

async fn update(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    input: std::result::Result<Json<UpdateInput>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let Json(input) = input?;
    change(server, principal, owner, name, ChangeInput::Update(input)).await
}

async fn remove(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    input: std::result::Result<Json<DeleteInput>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let Json(input) = input?;
    change(server, principal, owner, name, ChangeInput::Delete(input)).await
}

async fn upload_lfs(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(input): Query<LfsInput>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Error> {
    let repo = app::repository(&server, &principal, &key)?;
    let pointer = input.pointer(&repo.store)?;
    // Keep the browser UUID and CSRF boundary while sharing native LFS admission,
    // staging, grant revalidation, billing and integrity checks.
    Ok(
        crate::git::lfs::upload_object(&server, principal, repo, pointer, headers, request)
            .await
            .into_response(),
    )
}

async fn upload(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    input: std::result::Result<Json<UploadInput>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let Json(input) = input?;
    change(server, principal, owner, name, ChangeInput::Upload(input)).await
}

fn command_record(outcome: commands::Outcome) -> Result<commands::Record, Error> {
    match outcome {
        commands::Outcome::Saved(record) => Ok(*record),
        commands::Outcome::Conflict => Err(Error::RequestConflict),
        commands::Outcome::PreparationRequired => Err(Error::Preparation),
    }
}

// Recovery and writes must hash the same validated bytes, placement and actor.
// Only the write path may reserve a UUID or construct a Git commit.
async fn command_binding(
    server: &Server,
    repo: &crate::repository::Repository,
    actor: &crate::auth::Identity,
    input: &ChangeInput,
    publication_branch: &str,
    upload: Option<&validation::ValidatedUpload>,
    snapshot: Option<&lance::Entry>,
) -> Result<commands::Binding, Error> {
    let catalog = server.catalog().ok_or(app::Error::NotFound)?;
    let (catalog_document, _) = catalog
        .load_snapshot()
        .await
        .map_err(app::repository_access_error)?;
    let placement = catalog_document
        .repository_by_id(repo.id)
        .ok_or(app::Error::NotFound)?;
    // Capture catalog-relative placement, not a bucket/root-qualified path.
    // Full-root restore must not change this application's command identity.
    if placement.ownership_epoch != repo.ownership_epoch
        || placement.placement_generation != repo.identity.placement_generation()
    {
        return Err(Error::App(app::Error::RepositoryChanged));
    }
    if let Some(entry) = snapshot {
        return Ok(entry.binding(placement.prefix.clone()));
    }
    // Byte-bearing input is hashed here, never sent through the Cell envelope.
    Ok(commands::Binding {
        id: input.request_id(),
        repository: repo.id,
        reference: publication_branch.to_owned(),
        actor: crate::cells::directory::IdentityKey {
            issuer: actor.issuer.clone(),
            subject: actor.subject.clone(),
        },
        digest: *blake3::hash(
            &serde_json::to_vec(&(
                input.kind(),
                input.branch(),
                input.expected_head().to_ascii_lowercase(),
                publication_branch,
                input.expected_blob().map(|s| s.to_ascii_lowercase()),
                upload
                    .is_none()
                    .then(|| input.path_hex().to_ascii_lowercase()),
                input.message().trim(),
                input
                    .content()
                    .map(|s| *blake3::hash(s.as_bytes()).as_bytes()),
                upload.map(|u| &u.identities),
            ))
            .map_err(crate::Error::from)?,
        )
        .as_bytes(),
        kind: input.kind(),
        target: commands::Target {
            ownership_epoch: repo.ownership_epoch,
            placement_generation: repo.identity.placement_generation(),
            prefix: placement.prefix.clone(),
        },
    })
}

pub(super) async fn reviewed_commit(
    server: &Server,
    principal: &Principal,
    repo: &crate::repository::Repository,
    input: UploadInput,
) -> Result<Option<String>, Error> {
    let actor = app::actor(principal)?;
    let branch = publication_branch(&input.branch, input.new_branch.as_deref())?;
    let upload = validate_upload(&input.files, &repo.store)?;
    let input = ChangeInput::Upload(input);
    let binding =
        command_binding(server, repo, &actor, &input, &branch, Some(&upload), None).await?;
    let cell = app::repository_cell(server, repo)?;
    let record = match app::query_output(
        cell.client
            .query::<commands::Get>(&cell.target, None, binding)
            .await,
    )? {
        commands::Outcome::Saved(record) => record,
        // Get conceals both a missing and a mismatched binding. Neither proves
        // the command failed, even if the intended branch is currently absent.
        commands::Outcome::Conflict => return Ok(None),
        commands::Outcome::PreparationRequired => return Err(Error::Preparation),
    };
    let Some(intended) = record.intended else {
        return Ok(None);
    };
    let confirmed =
        receive::file_command_committed(server, principal, repo, &record.binding, &intended)
            .await?;
    Ok(confirmed.then_some(intended.new))
}

pub(super) async fn publish_reviewed(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    input: UploadInput,
) -> Result<String, Error> {
    change(server, principal, key.0, key.1, ChangeInput::Upload(input))
        .await
        .map(|(_, Json(output))| output.commit)
}

async fn change(
    server: Arc<Server>,
    principal: Principal,
    owner: String,
    name: String,
    input: ChangeInput,
) -> Result<(StatusCode, Json<ChangeOutput>), Error> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    publish(server, principal, repo, input, None).await
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum TableFile {
    Inline(String),
    Lfs(LfsInput),
}

pub(super) struct TableUpdate {
    pub request_id: uuid::Uuid,
    pub branch: String,
    pub expected_head: String,
    pub manifest: (String, ObjectId, String),
    pub files: BTreeMap<String, TableFile>,
}

pub(super) async fn publish_table(
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<crate::repository::Repository>,
    update: TableUpdate,
) -> Response {
    let (manifest, oid, content) = update.manifest;
    let mut files = vec![UploadFileInput {
        path_hex: super::representation::encode_hex(manifest.as_bytes()),
        content: Some(content),
        expected_blob: Some(oid.to_string()),
        content_base64: None,
        lfs: None,
    }];
    files.extend(update.files.into_iter().map(|(path, file)| {
        let (content_base64, lfs) = match file {
            TableFile::Inline(bytes) => (Some(bytes), None),
            TableFile::Lfs(pointer) => (None, Some(pointer)),
        };
        UploadFileInput {
            path_hex: super::representation::encode_hex(path.as_bytes()),
            content_base64,
            expected_blob: None,
            content: None,
            lfs,
        }
    }));
    let input = ChangeInput::Upload(UploadInput {
        request_id: update.request_id,
        message: format!("Publish Lance transaction {}", update.request_id),
        branch: update.branch,
        expected_head: update.expected_head,
        new_branch: None,
        files,
    });
    publish(server, principal, repo, input, None)
        .await
        .into_response()
}

// The marker is reviewable in Git. Only a committed file-command receipt
// can activate the matching snapshot in the repository Cell.
pub(super) async fn publish_snapshot(
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<crate::repository::Repository>,
    entry: &crate::cells::repository::lance::Entry,
) -> Result<String, Error> {
    let plan = &entry.plan;
    let path = format!(".crab/lance/{}/{}.json", plan.table, plan.request_id);
    let content = json!({"table": plan.table, "intent":entry.digest,
        "parent":plan.parent, "version":plan.version + 1})
    .to_string();
    let input = ChangeInput::Upload(UploadInput {
        request_id: plan.request_id,
        message: format!("Publish managed Lance snapshot {}", plan.request_id),
        branch: plan.branch.clone(),
        expected_head: plan.parent.clone(),
        new_branch: None,
        files: vec![UploadFileInput {
            path_hex: super::representation::encode_hex(path.as_bytes()),
            content: Some(content),
            expected_blob: None,
            content_base64: None,
            lfs: None,
        }],
    });
    let (_, Json(result)) = publish(server, principal, repo, input, Some(entry)).await?;
    Ok(result.commit)
}

async fn publish(
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<crate::repository::Repository>,
    input: ChangeInput,
    snapshot: Option<&lance::Entry>,
) -> Result<(StatusCode, Json<ChangeOutput>), Error> {
    let current = app::membership(&server, &principal, &repo).await?;
    if !current.principal.can_write(repo.id) {
        return Err(Error::Permission);
    }
    if input.request_id().is_nil() {
        return Err(Error::Input(
            "Refresh this page before sending a file command with a new request UUID",
        ));
    }
    validate_branch(input.branch())?;
    validate_message(input.message())?;
    let publication_branch = publication_branch(input.branch(), input.new_branch())?;
    // Git's null old ID explicitly requests creation. Missing or malformed
    // expectations must never silently turn an edit into a first commit.
    let expected = if input.expected_head() == "0000000000000000000000000000000000000000"
        && matches!(input, ChangeInput::Create(_) | ChangeInput::Upload(_))
        && input.new_branch().is_none()
    {
        None
    } else {
        Some(parse_oid(
            input.expected_head(),
            "Expected head must be a full SHA-1 commit ID",
        )?)
    };
    let (path, upload) = match &input {
        ChangeInput::Upload(i) => (None, Some(validate_upload(&i.files, &repo.store)?)),
        _ => (Some(validate_input(&input)?), None),
    };
    let actor = app::actor(&principal)?;
    let binding = command_binding(
        &server,
        &repo,
        &actor,
        &input,
        &publication_branch,
        upload.as_ref(),
        snapshot,
    )
    .await?;
    let (author_name, email) = crate::git::objects::commit_identity(&actor);
    let cell = app::repository_cell(&server, &repo)?;
    let record = command_record(app::command_output(
        cell.client
            .command::<commands::Reserve>(
                &cell.target,
                app::mutation_identity()?,
                commands::Reservation {
                    binding,
                    author: commands::Author {
                        name: author_name,
                        email,
                    },
                },
            )
            .await,
    )?)?;
    let result = |intended: &commands::Intended| {
        (
            input.status(),
            Json(ChangeOutput {
                request_id: record.binding.id,
                repository_id: repo.id,
                branch: intended.reference.clone(),
                commit: intended.new.clone(),
                path_hex: path.as_ref().map(|_| input.path_hex().to_ascii_lowercase()),
                paths_hex: upload.as_ref().map(|u| u.paths_hex.clone()),
            }),
        )
    };
    // Historical commitment precedes mutable HEAD/path predicates and rebuilding.
    if let Some(intended) = &record.intended
        && receive::file_command_committed(&server, &principal, &repo, &record.binding, intended)
            .await?
    {
        return Ok(result(intended));
    }
    let cancel = server.cancellation.child_token();
    let repository = repo.open_current(&server, server.options, &cancel).await?;
    let refs = repository.refs();
    let matches_head = match expected {
        Some(oid) => refs.find(input.branch()).is_some_and(|r| r.target == oid),
        None => refs.is_empty() && refs.unborn_head.as_deref() == Some(input.branch()),
    };
    if !matches_head {
        return Err(if record.intended.is_some() {
            Error::Uncertain(None)
        } else {
            Error::Conflict
        });
    }
    if publication_branch != input.branch()
        && repository
            .refs()
            .entries
            .iter()
            .any(|r| r.name == publication_branch)
    {
        return Err(if record.intended.is_some() {
            Error::Uncertain(None)
        } else {
            Error::BranchExists
        });
    }
    let operation = repository
        .operation(crab_remote_git::OperationKind::Repository, &cancel)
        .await?;
    let edits = if let Some(upload) = &upload {
        upload.edits.as_slice()
    } else {
        std::slice::from_ref(path.as_ref().ok_or(Error::Unsupported)?)
    };
    let built = build_commit(
        &repository,
        &operation,
        expected,
        edits,
        &record.author,
        record.seconds,
        input.message().trim(),
    )
    .await;
    let built = match finish_build(operation, built).await? {
        BuildOutcome::Committed(built) => built,
        BuildOutcome::Attributes => {
            return Err(Error::Input(
                "LFS tracking requires a regular .gitattributes file within the browser edit limits",
            ));
        }
        BuildOutcome::Exists => return Err(Error::Exists),
        BuildOutcome::Missing => return Err(Error::Missing),
        BuildOutcome::FileChanged => return Err(Error::FileChanged),
        BuildOutcome::Unsupported => return Err(Error::Unsupported),
        BuildOutcome::Unchanged => return Err(Error::Unchanged),
        BuildOutcome::NotDirectory => return Err(Error::NotDirectory),
    };
    let old = expected.filter(|_| publication_branch == input.branch());
    let intended = commands::Intended {
        reference: publication_branch.clone(),
        old: old.map(|oid| oid.to_string()),
        new: built.oid.to_string(),
        plan_id: record.binding.plan().map_err(app::Error::Cell)?,
    };
    let frozen = command_record(app::command_output(
        cell.client
            .command::<commands::Freeze>(
                &cell.target,
                app::mutation_identity()?,
                commands::FreezeInput {
                    binding: record.binding.clone(),
                    intended: intended.clone(),
                },
            )
            .await,
    )?)?;
    let frozen = frozen.intended.ok_or(Error::RequestConflict)?;
    let literals = built
        .objects
        .iter()
        .filter_map(|(kind, bytes)| {
            if *kind != Kind::Blob
                || !matches!(
                    crab_git::pointer_detect::classify(bytes),
                    crab_git::PointerKind::Crab(_)
                )
            {
                return None;
            }
            Some(object_id(Kind::Blob, bytes).map(|oid| (oid.to_string(), bytes.len() as u64)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(|e| Error::Build(Box::new(e.into())))?;
    if let Some(entry) = snapshot {
        // Freeze first. No Git publication can occur before the ledger pins
        // these private objects, and every Publishing intent is recoverable.
        let fresh = app::membership(&server, &principal, &repo).await?;
        if !fresh.principal.can_admin(repo.id) {
            return Err(Error::Permission);
        }
        app::command_output(
            cell.client
                .command::<lance::Change>(
                    &cell.target,
                    app::mutation_identity()?,
                    (
                        entry.plan.scope,
                        entry.plan.request_id,
                        entry.actor.clone(),
                        lance::Action::Publish,
                    ),
                )
                .await,
        )?
        .ok_or(Error::Conflict)?;
    }
    receive::publish_file_command(
        Arc::clone(&server),
        principal,
        (repo.config.owner.clone(), repo.config.name.clone()),
        crab_git::receive_plan::RefUpdate {
            name: frozen.reference.clone(),
            old,
            new: Some(built.oid),
        },
        built.objects,
        expected.and_then(|oid| visibility_base(input.branch(), &publication_branch, oid)),
        receive::FilePublication {
            binding: record.binding.clone(),
            intended: frozen.clone(),
            literal_blobs: literals,
        },
    )
    .await
    .map_err(|error| {
        if matches!(
            error,
            ReceiveError::Metadata(
                crab_metadata::error::MetadataError::PlanAlreadyAttempted { .. }
            )
        ) {
            Error::Uncertain(Some(Box::new(error)))
        } else {
            error.into()
        }
    })?;
    Ok(result(&frozen))
}

pub(super) fn validate_message(message: &str) -> Result<(), Error> {
    let message = message.trim();
    if message.is_empty()
        || message.chars().count() > MAX_MESSAGE_CHARS
        || message
            .chars()
            .any(|character| character.is_control() && character != '\n')
    {
        return Err(Error::Input("Commit message must contain 1–256 characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
