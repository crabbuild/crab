//! The Parquet conversion revision, `refs/convert/parquet`.
//!
//! The revision lists every prepared Split of the default branch head as
//! `{config}/{split}/NNNN.parquet`. A Parquet-native Split serves its own
//! Data_Files and a converted Split serves its derived file. Every file is
//! named by its SHA-256, so its ETag changes only when its bytes change.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_remote_git::{GitPath, OperationKind, Revision};
use futures_util::future::BoxFuture;
use gix_hash::ObjectId;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Caller, Hub, HubError,
    hub::{self, Stored},
};
use crate::{
    api::{
        artifact_content::{self, ContentRequest, Kind as StoredKind},
        datasets::{
            IndexError, Problem,
            hub::{Conversion as DataConversion, ConversionFile, FileSource, Snapshot},
        },
        read_admission,
    },
    app,
    auth::Principal,
    repository::Repository,
    server::Server,
};

/// The revision as clients send it, once or twice percent-encoded.
const REVISIONS: [&str; 2] = ["refs/convert/parquet", "refs%2Fconvert%2Fparquet"];

/// Whether a request names the conversion revision of a dataset.
pub(super) fn is_revision(kind: &str, revision: &str) -> bool {
    kind == "datasets" && REVISIONS.contains(&revision)
}

/// Whether a dataset request names a full commit ID, which pinned parquet
/// listings put in their URLs in place of the conversion revision.
pub(super) fn is_commit(kind: &str, revision: &str) -> bool {
    kind == "datasets" && matches!(Revision::parse(revision), Ok(Revision::Commit(_)))
}

/// One conversion file and the SHA-256 that names it.
struct Listed {
    name: String,
    sha256: [u8; 32],
    bytes: u64,
    source: FileSource,
}

struct Conversion {
    repository: Arc<Repository>,
    commit: ObjectId,
    files: Vec<Listed>,
    /// `(config, split)` of the selected Splits left out because they are
    /// queued for preparation or cannot be converted.
    pending: Vec<(String, String)>,
    failed: Vec<(String, String)>,
    /// Whether any Split of the layout lies inside, at, or above the paths,
    /// prepared or not.
    matched: bool,
}

/// Lists a conversion folder's files and folders, or every entry beneath it,
/// one page after `after` in path order, with the next page's cursor.
pub(super) async fn tree(
    hub: &Hub,
    principal: &Principal,
    (owner, name): (&str, &str),
    folder: &str,
    recursive: bool,
    after: Option<&[u8]>,
) -> Result<(Vec<Value>, Option<Vec<u8>>), HubError> {
    let folder = folder.trim_matches('/');
    let conversion = conversion(hub, principal, (owner, name), None, &[folder]).await?;
    let entries = entries(&conversion.files);
    if !folder.is_empty() && !matches!(entries.get(folder), Some(None)) {
        return Err(HubError::entry_not_found());
    }
    let depth = |path: &str| path.matches('/').count();
    let children = if folder.is_empty() {
        0
    } else {
        depth(folder) + 1
    };
    let selected: Vec<_> = entries
        .iter()
        .filter(|(path, _)| {
            (folder.is_empty()
                || path
                    .strip_prefix(folder)
                    .is_some_and(|rest| rest.starts_with('/')))
                && (recursive || depth(path) == children)
                && after.is_none_or(|after| path.as_bytes() > after)
        })
        .collect();
    let page = &selected[..selected.len().min(hub::PAGE_ENTRIES)];
    let items = page
        .iter()
        .map(|(path, file)| entry_json(&conversion, path, **file))
        .collect::<Result<_, _>>()?;
    let next = (selected.len() > page.len())
        .then(|| page.last().map(|(path, _)| path.as_bytes().to_vec()))
        .flatten();
    Ok((items, next))
}

/// The conversion files and folders at the requested paths; missing paths
/// are left out.
pub(super) async fn paths_info(
    hub: &Hub,
    principal: &Principal,
    (owner, name): (&str, &str),
    paths: &[String],
) -> Result<Vec<Value>, HubError> {
    let selected: Vec<_> = paths
        .iter()
        .map(String::as_str)
        .filter(|path| !path.is_empty())
        .collect();
    let conversion = conversion(hub, principal, (owner, name), None, &selected).await?;
    let entries = entries(&conversion.files);
    paths
        .iter()
        .filter_map(|path| entries.get(path.as_str()).map(|file| (path, *file)))
        .map(|(path, file)| entry_json(&conversion, path, file))
        .collect()
}

/// Serves `HEAD` and `GET` for one conversion file of the default branch
/// head, or of the commit `revision` names.
pub(super) async fn download(
    hub: &Hub,
    principal: &Principal,
    repository: (&str, &str),
    revision: Option<&str>,
    (path, method, headers): (&str, &Method, &HeaderMap),
) -> Result<Response, HubError> {
    let conversion = conversion(hub, principal, repository, revision, &[path]).await?;
    let file = conversion
        .files
        .iter()
        .find(|file| file.name == path)
        .ok_or_else(HubError::entry_not_found)?;
    let etag = format!("\"{}\"", hub::hex(&file.sha256));
    let mut response = if method == Method::HEAD {
        Body::empty().into_response()
    } else {
        content(hub, principal, &conversion, file, headers, &etag).await?
    };
    if !response.status().is_success() {
        return Err(HubError::from_response(&response));
    }
    let described = [
        (
            HeaderName::from_static("x-repo-commit"),
            conversion.commit.to_string(),
        ),
        (header::ETAG, etag.clone()),
        (HeaderName::from_static("x-linked-etag"), etag),
        (
            HeaderName::from_static("x-linked-size"),
            file.bytes.to_string(),
        ),
        (header::ACCEPT_RANGES, "bytes".to_owned()),
    ];
    for (name, value) in described {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    if method == Method::HEAD {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(file.bytes));
    }
    Ok(response)
}

/// A file's bytes, or the one range the request names: a derived file from
/// the repository's storage, a Data_File as the source revision serves it.
async fn content(
    hub: &Hub,
    principal: &Principal,
    conversion: &Conversion,
    file: &Listed,
    headers: &HeaderMap,
    etag: &str,
) -> Result<Response, HubError> {
    let admission =
        read_admission::acquire_bulk(&hub.server).map_err(|_| HubError::unavailable())?;
    let repository = &conversion.repository;
    let path = match &file.source {
        FileSource::Derived(path) => {
            let Ok(range) = crate::git::lfs::requested_range(headers, file.bytes, etag) else {
                return Ok((
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{}", file.bytes))],
                )
                    .into_response());
            };
            let unreadable = |_| HubError::internal("The converted file could not be read");
            let (meta, _, body) = repository
                .store
                .get_stream(path, range.clone())
                .await
                .map_err(unreadable)?;
            if meta.size != file.bytes {
                return Err(HubError::internal("The converted file has an invalid size"));
            }
            let length = range
                .as_ref()
                .map_or(file.bytes, |range| range.end - range.start);
            let mut response = (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                    (header::CONTENT_LENGTH, length.to_string()),
                ],
                Body::from_stream(body),
            )
                .into_response();
            if let Some(range) = range {
                *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                let value = format!("bytes {}-{}/{}", range.start, range.end - 1, file.bytes);
                if let Ok(value) = HeaderValue::from_str(&value) {
                    response.headers_mut().insert(header::CONTENT_RANGE, value);
                }
            }
            return Ok(read_admission::retain(response, admission));
        }
        FileSource::Data(path) => path,
    };
    let reader = hub.admit_repository(principal, repository).await?;
    let commit = Revision::Commit(conversion.commit);
    let pinned = hub.pin(repository, OperationKind::Content).await?;
    let read = async {
        let snapshot = pinned.git.snapshot(&commit, &pinned.operation).await?;
        let Some(described) = hub::describe(&snapshot, path, &pinned.operation).await? else {
            return Err(crab_remote_git::Error::PathNotFound);
        };
        let blob = match described.stored {
            Stored::Git => Some(snapshot.read_blob(path, &pinned.operation).await?.bytes),
            Stored::Lfs { .. } | Stored::Crab { .. } => None,
        };
        Ok((described.stored, blob))
    }
    .await;
    let (stored, blob) = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    if let Some(bytes) = blob {
        let response = hub::blob_response(headers, bytes, etag);
        return Ok(read_admission::retain(response, admission));
    }
    drop(admission);
    let kind = match stored {
        Stored::Crab { .. } => StoredKind::Crab,
        Stored::Git | Stored::Lfs { .. } => StoredKind::Lfs,
    };
    let headers = forwarded(headers, etag);
    artifact_content::stored_content(
        &hub.server,
        &reader,
        repository,
        kind,
        &commit,
        path,
        ContentRequest::immediate(Method::GET, &headers),
    )
    .await
    .map_err(|error| HubError::from_response(&error.into_response()))
}

/// Stored downloads compare `If-Range` with their own validator, so the
/// conversion ETag is checked here: a match keeps the range and a mismatch
/// asks for the whole file, as `If-Range` requires.
fn forwarded(headers: &HeaderMap, etag: &str) -> HeaderMap {
    let mut headers = headers.clone();
    if let Some(value) = headers.remove(header::IF_RANGE)
        && value.as_bytes() != etag.as_bytes()
    {
        headers.remove(header::RANGE);
    }
    headers
}

/// The Parquet listing query.
#[derive(Deserialize)]
pub(super) struct Listing {
    revision: Option<String>,
}

type Grouped = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// `GET /api/datasets/{owner}/{name}/parquet`: `{config: {split: [url]}}`.
pub(super) async fn parquet(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    Query(query): Query<Listing>,
    headers: HeaderMap,
) -> Result<Json<Grouped>, HubError> {
    let address = (kind.as_str(), owner.as_str(), name.as_str());
    let revision = query.revision.as_deref();
    let grouped = urls(&hub, &principal, address, revision, &headers, "").await?;
    Ok(Json(grouped))
}

/// `GET /api/datasets/{owner}/{name}/parquet/{config}`: `{split: [url]}`.
pub(super) async fn parquet_config(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, config)): Path<(String, String, String, String)>,
    Query(query): Query<Listing>,
    headers: HeaderMap,
) -> Result<Json<BTreeMap<String, Vec<String>>>, HubError> {
    let address = (kind.as_str(), owner.as_str(), name.as_str());
    let revision = query.revision.as_deref();
    let mut grouped = urls(&hub, &principal, address, revision, &headers, &config).await?;
    Ok(Json(grouped.remove(&config).unwrap_or_default()))
}

/// `GET /api/datasets/{owner}/{name}/parquet/{config}/{split}`: `[url]`.
pub(super) async fn parquet_split(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, config, split)): Path<(String, String, String, String, String)>,
    Query(query): Query<Listing>,
    headers: HeaderMap,
) -> Result<Json<Vec<String>>, HubError> {
    let address = (kind.as_str(), owner.as_str(), name.as_str());
    let revision = query.revision.as_deref();
    let selected = format!("{config}/{split}");
    let mut grouped = urls(&hub, &principal, address, revision, &headers, &selected).await?;
    let files = grouped
        .remove(&config)
        .and_then(|mut splits| splits.remove(&split));
    Ok(Json(files.unwrap_or_default()))
}

/// The `resolve` URLs of the prepared Splits at or below `selected`, by
/// Configuration and Split. Without `revision` they name the conversion
/// revision. With one they name the commit it resolves to, so they keep
/// serving that commit's files after the branch moves.
async fn urls(
    hub: &Hub,
    principal: &Principal,
    (kind, owner, name): (&str, &str, &str),
    revision: Option<&str>,
    headers: &HeaderMap,
    selected: &str,
) -> Result<Grouped, HubError> {
    if kind != "datasets" {
        return Err(HubError::not_found());
    }
    let revision = revision.filter(|revision| !is_revision(kind, revision));
    let snapshot = crate::api::datasets::hub::open(&hub.server, principal, owner, name, revision)
        .await
        .map_err(problem)?;
    let base = hub.base(headers);
    let pinned = revision.is_some();
    let listed = resolve_urls(hub, &snapshot, (owner, name), pinned, &base, selected).await?;
    if !listed.matched {
        return Err(HubError::new(StatusCode::NOT_FOUND, "Config not found"));
    }
    let mut grouped = Grouped::new();
    for file in listed.files {
        grouped
            .entry(file.config)
            .or_default()
            .entry(file.split)
            .or_default()
            .push(file.url);
    }
    Ok(grouped)
}

/// One prepared Split file and the URL that downloads it.
pub(super) struct ParquetUrl {
    pub(super) config: String,
    pub(super) split: String,
    pub(super) filename: String,
    pub(super) url: String,
    pub(super) bytes: u64,
}

/// The prepared files of a snapshot at or below `selected`, and the Splits
/// left out of them.
pub(super) struct Urls {
    pub(super) files: Vec<ParquetUrl>,
    pub(super) pending: Vec<(String, String)>,
    pub(super) failed: Vec<(String, String)>,
    /// Whether any Split lies inside, at, or above `selected`.
    pub(super) matched: bool,
}

/// The `resolve` URLs under `base` of the prepared Splits at or below
/// `selected`, in layout order. Unpinned URLs name the conversion revision.
/// Pinned ones name the snapshot's commit, so they keep serving that commit's
/// files after the branch moves. Both the Hub listing and the Viewer build
/// URLs here so they never disagree.
pub(super) async fn resolve_urls(
    hub: &Hub,
    snapshot: &Snapshot,
    (owner, name): (&str, &str),
    pinned: bool,
    base: &str,
    selected: &str,
) -> Result<Urls, HubError> {
    let conversion = listed(hub, snapshot, (owner, name), &[selected]).await?;
    let revision = if pinned {
        conversion.commit.to_string()
    } else {
        REVISIONS[1].to_owned()
    };
    let root = format!(
        "{base}/datasets/{}/{}/resolve/{revision}",
        urlencoding::encode(owner),
        urlencoding::encode(name),
    );
    let files = conversion
        .files
        .iter()
        .filter_map(|file| {
            let mut segments = file.name.splitn(3, '/');
            let (Some(config), Some(split), Some(filename)) =
                (segments.next(), segments.next(), segments.next())
            else {
                return None;
            };
            let encoded: Vec<_> = file.name.split('/').map(urlencoding::encode).collect();
            Some(ParquetUrl {
                config: config.to_owned(),
                split: split.to_owned(),
                filename: filename.to_owned(),
                url: format!("{root}/{}", encoded.join("/")),
                bytes: file.bytes,
            })
        })
        .collect();
    Ok(Urls {
        files,
        pending: conversion.pending,
        failed: conversion.failed,
        matched: conversion.matched,
    })
}

/// The conversion files of the prepared Splits inside, at, or above any of
/// `paths`, in layout order, at the default branch head or at `revision`.
/// An empty path selects all.
///
/// Unprepared Splits are queued and left out. Failed, unsupported and
/// sharded Splits have no files to list and are left out too.
async fn conversion(
    hub: &Hub,
    principal: &Principal,
    (owner, name): (&str, &str),
    revision: Option<&str>,
    paths: &[&str],
) -> Result<Conversion, HubError> {
    let snapshot = crate::api::datasets::hub::open(&hub.server, principal, owner, name, revision)
        .await
        .map_err(problem)?;
    listed(hub, &snapshot, (owner, name), paths).await
}

/// [`conversion`] of an opened snapshot.
async fn listed(
    hub: &Hub,
    snapshot: &Snapshot,
    (owner, name): (&str, &str),
    paths: &[&str],
) -> Result<Conversion, HubError> {
    let repository = hub
        .server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .ok_or_else(HubError::repository_not_found)?;
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let mut splits = Vec::new();
    let (mut pending, mut failed) = (Vec::new(), Vec::new());
    let mut matched = false;
    for configuration in snapshot.layout() {
        for split in &configuration.splits {
            let (config, split) = (configuration.name.as_str(), split.name.as_str());
            let prefix = format!("{config}/{split}");
            if !paths.iter().any(|path| related(path, &prefix)) {
                continue;
            }
            matched = true;
            match converted(snapshot, &hub.server, config, split).await {
                Ok(conversion) => splits.push(conversion.files),
                // Queuing reads job records only and repeats harmlessly. A
                // full queue leaves the Split for a later listing to queue.
                Err(Problem::ParquetPending) => {
                    pending.push((config.to_owned(), split.to_owned()));
                    if let Err(error) = snapshot.queue(&hub.server, config, split).await {
                        tracing::debug!(repository = %repository.id, config, split, %error,
                            "Conversion revision could not queue a split");
                    }
                }
                Err(
                    error @ (Problem::Conversion(_)
                    | Problem::Capability
                    | Problem::Unsupported
                    | Problem::Builder(_)
                    | Problem::Index(IndexError::Input(_))),
                ) => {
                    failed.push((config.to_owned(), split.to_owned()));
                    tracing::debug!(repository = %repository.id, config, split, %error,
                        "Conversion revision omits a split");
                }
                Err(error) => return Err(problem(error)),
            }
        }
    }
    let commit = snapshot.commit();
    let files = identified(hub, &repository, commit, splits).await?;
    Ok(Conversion {
        repository,
        commit,
        files,
        pending,
        failed,
        matched,
    })
}

// Boxing checks the conversion future is Send where its lifetimes are
// concrete; rustc cannot prove it inside the handler futures that await it.
fn converted<'a>(
    snapshot: &'a Snapshot,
    server: &'a Server,
    config: &'a str,
    split: &'a str,
) -> BoxFuture<'a, Result<DataConversion, Problem>> {
    Box::pin(snapshot.conversion(server, config, split))
}

/// Names every file by its SHA-256. A Crab file's comes from the Hub
/// identity index in one batched lookup. A Split with a file the index does
/// not know is left out whole, because hashing the file here would read all
/// of it on every listing, and a partial Split would drop rows.
async fn identified(
    hub: &Hub,
    repository: &Repository,
    commit: ObjectId,
    splits: Vec<Vec<ConversionFile>>,
) -> Result<Vec<Listed>, HubError> {
    let unknown: Vec<&GitPath> = splits
        .iter()
        .flatten()
        .filter(|file| file.sha256.is_none())
        .filter_map(|file| match &file.source {
            FileSource::Data(path) => Some(path),
            FileSource::Derived(_) => None,
        })
        .collect();
    let mut hashes = BTreeMap::new();
    if !unknown.is_empty() {
        let pinned = hub.pin(repository, OperationKind::Repository).await?;
        let read = async {
            let snapshot = pinned
                .git
                .snapshot(&Revision::Commit(commit), &pinned.operation)
                .await?;
            let mut found = Vec::with_capacity(unknown.len());
            for path in unknown {
                let described = hub::describe(&snapshot, path, &pinned.operation).await?;
                if let Some(Stored::Crab { hash, .. }) = described.map(|file| file.stored) {
                    found.push((path.as_bytes().to_vec(), hash));
                }
            }
            Ok(found)
        }
        .await;
        hashes = pinned
            .operation
            .finish(read)
            .await
            .map_err(HubError::read)?
            .into_iter()
            .collect();
    }
    let identities = if hashes.is_empty() {
        BTreeMap::new()
    } else {
        super::dedup::file_identities(
            &hub.server,
            repository.id,
            hashes.values().copied().collect(),
        )
        .await
    };
    let mut listed = Vec::new();
    'splits: for files in splits {
        let mut split = Vec::with_capacity(files.len());
        for file in files {
            let sha256 = file.sha256.or_else(|| match &file.source {
                FileSource::Data(path) => hashes
                    .get(path.as_bytes())
                    .and_then(|hash| identities.get(hash))
                    .filter(|identity| identity.size == file.bytes)
                    .map(|identity| identity.sha256),
                FileSource::Derived(_) => None,
            });
            let Some(sha256) = sha256 else {
                tracing::debug!(repository = %repository.id, file = %file.name,
                    "Conversion revision omits a split whose file has no recorded SHA-256");
                continue 'splits;
            };
            split.push(Listed {
                name: file.name,
                sha256,
                bytes: file.bytes,
                source: file.source,
            });
        }
        listed.extend(split);
    }
    Ok(listed)
}

/// Every file by name, and every folder above one as `None`.
fn entries(files: &[Listed]) -> BTreeMap<&str, Option<&Listed>> {
    let mut entries = BTreeMap::new();
    for file in files {
        let mut end = 0;
        while let Some(slash) = file.name[end..].find('/') {
            end += slash;
            entries.entry(&file.name[..end]).or_insert(None);
            end += 1;
        }
        entries.insert(file.name.as_str(), Some(file));
    }
    entries
}

/// Whether the Split at `{config}/{split}` lies inside, at, or above `path`.
fn related(path: &str, split: &str) -> bool {
    let path = path.trim_matches('/');
    let below = |outer: &str, inner: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    path.is_empty() || path == split || below(path, split) || below(split, path)
}

/// A file as an LFS file, as the Hub lists its conversion. The pointer that
/// would name these bytes supplies the Git `oid`. A folder's `oid` is the
/// commit, which with preparation state determines its contents.
fn entry_json(
    conversion: &Conversion,
    path: &str,
    file: Option<&Listed>,
) -> Result<Value, HubError> {
    let Some(file) = file else {
        return Ok(json!({
            "type": "directory",
            "path": path,
            "oid": conversion.commit.to_string(),
        }));
    };
    let pointer = crab_git::LfsPointer {
        oid: file.sha256,
        size: file.bytes,
        extensions: Vec::new(),
    }
    .serialize();
    let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, &pointer)
        .map_err(|_| HubError::internal("The conversion file could not be named"))?;
    Ok(json!({
        "type": "file",
        "path": file.name,
        "oid": oid.to_string(),
        "size": file.bytes,
        "lfs": {
            "oid": hub::hex(&file.sha256),
            "size": file.bytes,
            "pointerSize": pointer.len(),
        },
    }))
}

/// The Hub answer for a dataset read. An unreadable repository is missing.
fn problem(problem: Problem) -> HubError {
    if matches!(problem, Problem::Access(app::Error::NotFound)) {
        return HubError::repository_not_found();
    }
    let response = problem.into_response();
    if response.status() == StatusCode::NOT_FOUND {
        return HubError::revision_not_found();
    }
    HubError::from_response(&response)
}

#[cfg(test)]
mod tests {
    use super::related;

    #[test]
    fn related_selects_splits_inside_at_or_above_a_path() {
        let cases = [
            ("", true),
            ("default", true),
            ("default/train", true),
            ("default/train/0000.parquet", true),
            ("defaults", false),
            ("default/training", false),
            ("other", false),
        ];
        let selected: Vec<_> = cases
            .iter()
            .map(|(path, _)| related(path, "default/train"))
            .collect();
        let expected: Vec<_> = cases.iter().map(|(_, related)| *related).collect();
        assert_eq!(selected, expected);
    }
}
