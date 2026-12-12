//! Hub writes around commits: repository and branch creation, and the
//! upload mode of each file a commit will add.

use std::{collections::BTreeSet, path::Path as FsPath, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use crab_git::PointerKind;
use crab_remote_git::{
    EntryKind, Error as ReadError, GitPath, OperationContext, OperationKind, RemoteGitSnapshot,
};
use crab_s3_gateway::protocol::DEFAULT_GIT_BLOB_MAX_BYTES;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::Instrument as _;
use uuid::Uuid;

use super::{
    Caller, Hub, HubError,
    hub::{self, Stored},
};
use crate::{api::revalidation::shared_cause, git::receive};

#[derive(Deserialize)]
pub(super) struct NewRepository {
    name: String,
    organization: Option<String>,
    visibility: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// Creates a personal or organization repository through the native API.
/// An existing repository answers 409 with its URL, which `exist_ok`
/// clients read.
pub(super) async fn create_repository(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    headers: HeaderMap,
    Json(input): Json<NewRepository>,
) -> Result<Response, HubError> {
    let (login, _) = hub.login(&principal).await?;
    let owner = input.organization.unwrap_or_else(|| login.clone());
    let visibility = match input.visibility.as_deref() {
        None => None,
        Some(visibility @ ("public" | "private")) => Some(visibility),
        Some(_) => return Err(HubError::bad_request("Choose public or private visibility")),
    };
    let mut body = json!({"request_id": Uuid::now_v7(), "name": input.name, "description": ""});
    if let Some(visibility) = visibility {
        body["visibility"] = json!(visibility);
    }
    let native = hub.native(principal.clone()).with_hub_initial_attributes();
    let route = if owner.eq_ignore_ascii_case(&login) {
        "/api/repos/creation".to_owned()
    } else {
        let organization = native
            .get(&format!(
                "/api/organizations/by-handle/{}",
                urlencoding::encode(&owner)
            ))
            .await
            .map_err(HubError::native)?;
        let id = organization["organization"]["id"]
            .as_str()
            .ok_or_else(|| HubError::internal("The organization lookup failed"))?;
        format!("/api/organizations/{id}/repositories/creation")
    };
    let prefix = match input.kind.as_deref() {
        Some("dataset") => "datasets/",
        Some("space") => "spaces/",
        _ => "",
    };
    let base = hub.base(&headers);
    // A disconnect after catalog reservation must not abandon initialization.
    // A native timeout can be retried with the same bound submission.
    let created = hub
        .server
        .receives
        .spawn(
            async move {
                match native.send(Method::POST, &route, None, Some(&body)).await {
                    Err(failure) if failure.status == StatusCode::GATEWAY_TIMEOUT => {
                        native.send(Method::POST, &route, None, Some(&body)).await
                    }
                    response => response,
                }
            }
            .in_current_span(),
        )
        .await
        .map_err(|_| HubError::unavailable())?;
    match created {
        Ok(created) => {
            let url = format!(
                "{base}/{prefix}{}/{}",
                created["owner"].as_str().unwrap_or(&owner),
                created["name"].as_str().unwrap_or(&input.name)
            );
            Ok(Json(json!({"url": url})).into_response())
        }
        Err(failure) if failure.status == StatusCode::CONFLICT => {
            // After a lost response the catalog name can exist before the first
            // Git commit. Initialize the current incarnation with native policy.
            let kind = match prefix {
                "datasets/" => "datasets",
                "spaces/" => "spaces",
                _ => "models",
            };
            match hub.writer(&principal, kind, &owner, &input.name).await {
                Ok((repository, writer)) => {
                    crate::api::initialize_hub_repository(&hub.server, &writer, &repository)
                        .await
                        .map_err(|error| HubError::from_response(&error.into_response()))?
                }
                Err(error)
                    if matches!(error.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN) => {}
                Err(error) => return Err(error),
            }

            let url = format!("{base}/{prefix}{owner}/{}", input.name);
            Ok((
                StatusCode::CONFLICT,
                Json(json!({"error": failure.message, "url": url})),
            )
                .into_response())
        }
        Err(failure) => Err(HubError::native(failure)),
    }
}

/// Model cards need no validation here.
pub(super) async fn validate_yaml() -> Json<Value> {
    Json(json!({"errors": [], "warnings": []}))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct NewBranch {
    starting_point: Option<String>,
}

/// Creates a branch at a revision, the default branch's head by default.
pub(super) async fn create_branch(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, branch)): Path<(String, String, String, String)>,
    body: Bytes,
) -> Result<Json<Value>, HubError> {
    let input: NewBranch = if body.is_empty() {
        NewBranch::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| HubError::bad_request("The request is invalid"))?
    };
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    let reference = crate::api::branch_ref(&branch).map_err(HubError::bad_request)?;
    let start = super::pulls::revision(
        &hub,
        &repository,
        input.starting_point.as_deref().unwrap_or("main"),
    )
    .await?;
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let exists = pinned.git.refs().find(&reference).is_some();
    let start = pinned.hub_revision(&repository, start);
    let start = pinned
        .git
        .snapshot(&start, &pinned.operation)
        .await
        .map(|snapshot| snapshot.commit_oid());
    let start = pinned
        .operation
        .finish(start)
        .await
        .map_err(HubError::read)?;
    if exists {
        return Err(HubError::new(
            StatusCode::CONFLICT,
            "The branch already exists",
        ));
    }
    receive::create_branch(
        Arc::clone(&hub.server),
        writer,
        (owner, name),
        reference,
        start,
    )
    .await
    .map_err(HubError::publication)?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub(super) struct Preupload {
    files: Vec<PreuploadFile>,
    #[serde(rename = "gitIgnore")]
    git_ignore: Option<String>,
}

#[derive(Deserialize)]
struct PreuploadFile {
    path: String,
    sample: String,
    size: u64,
}

/// How each file should upload. Large files, pointer-shaped files, and
/// paths that hold a stored file upload over Xet; the rest travel inside
/// the commit. `oid` lets clients skip files that did not change.
pub(super) async fn preupload(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, requested)): Path<(String, String, String, String)>,
    Json(input): Json<Preupload>,
) -> Result<Json<Value>, HubError> {
    let (repository, _) = hub.writer(&principal, &kind, &owner, &name).await?;
    let revision = super::pulls::revision(&hub, &repository, &requested).await?;
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        // A new repository holds nothing until its first commit creates
        // the default branch.
        let snapshot = if pinned.git.refs().entries.is_empty() {
            None
        } else {
            Some(pinned.git.snapshot(&revision, &pinned.operation).await?)
        };
        let mut metadata = gix_attributes::search::MetadataCollection::default();
        let search = match &snapshot {
            Some(snapshot) => {
                attributes(snapshot, &pinned.operation, &input.files, &mut metadata).await?
            }
            None => gix_attributes::Search::default(),
        };
        let ignore = root_ignore(
            snapshot.as_ref(),
            &pinned.operation,
            input.git_ignore.as_deref(),
        )
        .await?;
        let mut files = Vec::with_capacity(input.files.len());
        for file in &input.files {
            let path = GitPath::new(file.path.clone().into_bytes());
            if let Ok(path) = &path
                && ignored(&ignore, path)
            {
                files.push((
                    json!({"path": file.path, "uploadMode": "regular", "shouldIgnore": true, "oid": null}),
                    None,
                ));
                continue;
            }
            let held = match (&snapshot, path) {
                (Some(snapshot), Ok(path)) => held(snapshot, &path, &pinned.operation).await?,
                _ => None,
            };
            let mut matched = gix_attributes::search::Outcome::default();
            matched.initialize_with_selection(&metadata, ["filter"]);
            search.pattern_matching_relative_path(
                file.path.as_bytes().into(),
                gix_glob::pattern::Case::Sensitive,
                Some(false),
                &mut matched,
            );
            let tracked = matched.iter_selected().any(|entry| {
                entry.assignment.state.as_bstr().is_some_and(|filter| {
                    matches!(AsRef::<[u8]>::as_ref(filter), b"crab" | b"lfs" | b"xet")
                })
            });
            // Datasets releases its temporary Parquet after preupload, even
            // when the repository was provisioned without Hub attributes.
            let parquet = kind == "datasets" && file.path.ends_with(".parquet");
            let native = held.as_ref().and_then(|held| match &held.stored {
                Stored::Crab { hash, .. } => Some((*hash, held.size)),
                _ => None,
            });
            files.push((upload_mode(file, held.as_ref(), tracked || parquet), native));
        }
        Ok(files)
    }
    .await;
    let files = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    let hashes = files
        .iter()
        .filter_map(|(_, native)| native.map(|(hash, _)| hash))
        .collect();
    let identities = super::dedup::file_identities(&hub.server, repository.id, hashes).await;
    let files: Vec<_> = files
        .into_iter()
        .map(|(mut response, native)| {
            if let Some((hash, size)) = native
                && let Some(identity) = identities
                    .get(&hash)
                    .filter(|identity| identity.size == size)
            {
                response["oid"] = json!(hub::hex(&identity.sha256));
            }
            response
        })
        .collect();
    Ok(Json(json!({"files": files})))
}

async fn root_ignore(
    snapshot: Option<&RemoteGitSnapshot>,
    operation: &OperationContext,
    override_rules: Option<&str>,
) -> crab_remote_git::Result<gix_ignore::Search> {
    let mut search = gix_ignore::Search::default();
    let contents = match (override_rules, snapshot) {
        (Some(rules), _) => Bytes::copy_from_slice(rules.as_bytes()),
        (None, Some(snapshot)) => {
            let path = GitPath::new(b".gitignore".to_vec())?;
            match snapshot.entry(&path, operation).await? {
                Some(entry) if entry.kind == EntryKind::Blob => {
                    snapshot.read_blob(&path, operation).await?.bytes
                }
                _ => return Ok(search),
            }
        }
        (None, None) => return Ok(search),
    };
    search.add_patterns_buffer(
        &contents,
        ".gitignore",
        None,
        gix_ignore::search::Ignore::default(),
    );
    Ok(search)
}

fn ignored(search: &gix_ignore::Search, path: &GitPath) -> bool {
    let path = path.as_bytes();
    // A child negation cannot override an excluded ancestor in Git.
    path.iter()
        .enumerate()
        .filter_map(|(offset, &byte)| (byte == b'/').then_some((&path[..offset], true)))
        .chain(std::iter::once((path, false)))
        .any(|(prefix, directory)| {
            search
                .pattern_matching_relative_path(
                    prefix.into(),
                    Some(directory),
                    gix_glob::pattern::Case::Sensitive,
                )
                .is_some_and(|matched| !matched.pattern.is_negative())
        })
}

async fn attributes(
    snapshot: &RemoteGitSnapshot,
    operation: &OperationContext,
    files: &[PreuploadFile],
    metadata: &mut gix_attributes::search::MetadataCollection,
) -> crab_remote_git::Result<gix_attributes::Search> {
    let mut search = gix_attributes::Search::default();
    let mut directories = BTreeSet::from([""]);
    for file in files {
        if GitPath::new(file.path.as_bytes().to_vec()).is_ok() {
            directories.extend(
                file.path
                    .match_indices('/')
                    .map(|(offset, _)| &file.path[..=offset]),
            );
        }
    }
    // Load each ancestor once, in root-to-leaf Git precedence.
    for directory in directories {
        let source = format!("{directory}.gitattributes");
        let path = GitPath::new(source.clone().into_bytes())?;
        match snapshot.entry(&path, operation).await {
            Ok(Some(entry)) if entry.kind == EntryKind::Blob => {
                let blob = snapshot.read_blob(&path, operation).await?;
                search.add_patterns_buffer(
                    &blob.bytes,
                    source.into(),
                    Some(FsPath::new("")),
                    metadata,
                    directory.is_empty(),
                );
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    shared_cause(&error),
                    ReadError::PathNotFound | ReadError::PathComponentNotTree { .. }
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(search)
}

fn upload_mode(file: &PreuploadFile, held: Option<&hub::File>, tracked: bool) -> Value {
    let sample = base64::engine::general_purpose::STANDARD
        .decode(&file.sample)
        .unwrap_or_default();
    let stored = held.is_some_and(|held| !matches!(held.stored, Stored::Git));
    let lfs = file.size > DEFAULT_GIT_BLOB_MAX_BYTES
        || stored
        || tracked
        || !matches!(crab_git::classify(&sample), PointerKind::NotAPointer);
    json!({
        "path": file.path,
        "uploadMode": if lfs { "lfs" } else { "regular" },
        "shouldIgnore": false,
        "oid": held.and_then(hub::File::upload_oid),
    })
}

/// The file at `path`, or `None` where no file is.
async fn held(
    snapshot: &RemoteGitSnapshot,
    path: &GitPath,
    operation: &OperationContext,
) -> crab_remote_git::Result<Option<hub::File>> {
    match hub::describe(snapshot, path, operation).await {
        Err(error)
            if matches!(
                shared_cause(&error),
                ReadError::PathNotFound
                    | ReadError::EntryNotBlob { .. }
                    | ReadError::PathComponentNotTree { .. }
            ) =>
        {
            Ok(None)
        }
        result => result,
    }
}
