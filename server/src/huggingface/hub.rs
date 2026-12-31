//! Hub reads: the caller, repository information, file listings, and file
//! content at `resolve` URLs.
//!
//! A Git file is served from its blob, a Git LFS file from its LFS object,
//! and a Crab file from its Xet artifacts. Crab files also name their Xet
//! hash, so clients with `hf_xet` download them over the Xet CAS protocol.

use std::{ops::Range, time::Duration};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use crab_git::PointerKind;
use crab_remote_git::{
    ContentClassification, EntryKind, GitPath, OperationContext, OperationKind, PageRequest,
    RemoteGitRepository, RemoteGitSnapshot, Revision, TreeEntry,
};
use futures_util::{StreamExt as _, TryStreamExt as _};
use gix_hash::ObjectId;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::DropGuard;

use super::{Caller, Hub, HubError};
use crate::{
    api::{
        artifact_content::{self, Kind as StoredKind},
        read_admission,
        revalidation::shared_cause,
    },
    auth::{Principal, personal_tokens::Scope},
    cells::{Address, directory::IdentityKey, xet_index::FileIdentity},
    repository::Repository,
};

/// Entries per listing page, as the Hub pages unexpanded trees.
pub(super) const PAGE_ENTRIES: usize = 1000;
/// Pointer reads in flight while describing one listing page.
const DESCRIBE_CONCURRENCY: usize = 16;
/// Children read per directory page.
const DIRECTORY_PAGE: usize = 5000;
// A metadata request can backfill one large file or a bounded set of shards.
const IDENTITY_BACKFILL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const IDENTITY_BACKFILL_TIME: Duration = Duration::from_secs(60);

/// How a file's content is stored.
pub(super) enum Stored {
    Git,
    Lfs { sha256: [u8; 32], pointer_size: u64 },
    Crab { hash: [u8; 32], pointer_size: u64 },
}

/// What a Hub client learns about one file.
pub(super) struct File {
    path: String,
    oid: ObjectId,
    pub(super) size: u64,
    pub(super) stored: Stored,
}

impl File {
    /// The identity a client caches the file under: the Git blob for Git
    /// files, the SHA-256 for LFS files, and the BLAKE3 hash for Crab files.
    fn etag(&self) -> String {
        match &self.stored {
            Stored::Git => self.oid.to_string(),
            Stored::Lfs { sha256, .. } => hex(sha256),
            Stored::Crab { hash, .. } => xet_hash(hash),
        }
    }

    /// The identity a client compares with its local file to skip an
    /// unchanged upload: the Git blob, or the LFS object's SHA-256. A Crab
    /// file's SHA-256 is unknown here, so it always uploads.
    pub(super) fn upload_oid(&self) -> Option<String> {
        match &self.stored {
            Stored::Git => Some(self.oid.to_string()),
            Stored::Lfs { sha256, .. } => Some(hex(sha256)),
            Stored::Crab { .. } => None,
        }
    }

    fn json(&self) -> Value {
        let mut value = json!({
            "type": "file",
            "path": self.path,
            "oid": self.oid.to_string(),
            "size": self.size,
        });
        match &self.stored {
            Stored::Git => {}
            Stored::Lfs {
                sha256,
                pointer_size,
            } => {
                value["lfs"] = json!({
                    "oid": hex(sha256),
                    "size": self.size,
                    "pointerSize": pointer_size,
                });
            }
            Stored::Crab { hash, .. } => value["xetHash"] = json!(xet_hash(hash)),
        }
        value
    }

    /// The file as a repository's sibling, whose LFS details name the
    /// SHA-256 `sha256` where a tree entry names it `oid`.
    fn sibling(&self) -> Value {
        let lfs = match &self.stored {
            Stored::Lfs {
                sha256,
                pointer_size,
            } => json!({
                "sha256": hex(sha256),
                "size": self.size,
                "pointerSize": pointer_size,
            }),
            Stored::Git | Stored::Crab { .. } => Value::Null,
        };
        json!({
            "rfilename": self.path,
            "size": self.size,
            "blobId": self.oid.to_string(),
            "lfs": lfs,
        })
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The Xet name of a Crab file, its BLAKE3 hash as Xet orders hash words.
pub(super) fn xet_hash(hash: &[u8; 32]) -> String {
    crab_xet::hash::merkle_hex_from_bytes(hash)
}

fn directory_json(entry: &TreeEntry) -> Option<Value> {
    Some(json!({
        "type": "directory",
        "path": std::str::from_utf8(entry.path.as_bytes()).ok()?,
        "oid": entry.oid.to_string(),
    }))
}

/// Describes the file at `path`, reading pointers for their stored identity.
/// Links and submodules are not Hub files.
pub(super) async fn describe(
    snapshot: &RemoteGitSnapshot,
    path: &GitPath,
    operation: &OperationContext,
) -> crab_remote_git::Result<Option<File>> {
    let Ok(name) = std::str::from_utf8(path.as_bytes()) else {
        return Ok(None);
    };
    let metadata = snapshot.blob_metadata(path, operation).await?;
    if metadata.kind != EntryKind::Blob {
        return Ok(None);
    }
    let stored = match metadata.classification {
        ContentClassification::OrdinaryGit => Stored::Git,
        ContentClassification::LfsPointer | ContentClassification::CrabPointer => {
            let blob = snapshot.read_blob(path, operation).await?;
            match crab_git::classify(&blob.bytes) {
                PointerKind::Lfs(pointer) => Stored::Lfs {
                    sha256: pointer.oid,
                    pointer_size: metadata.git_size,
                },
                PointerKind::Crab(pointer) => Stored::Crab {
                    hash: pointer.file_hash,
                    pointer_size: metadata.git_size,
                },
                PointerKind::NotAPointer => Stored::Git,
            }
        }
    };
    Ok(Some(File {
        path: name.to_owned(),
        oid: metadata.oid,
        size: metadata.logical_size.unwrap_or(metadata.git_size),
        stored,
    }))
}

/// A repository read pinned to one revision. The guard cancels the read's
/// storage work when the request ends.
pub(super) struct Pinned {
    pub(super) git: RemoteGitRepository,
    pub(super) operation: OperationContext,
    _cancel_on_drop: DropGuard,
}

impl Pinned {
    pub(super) fn hub_revision(&self, repository: &Repository, revision: Revision) -> Revision {
        if let Revision::Reference(name) = &revision
            && let Some(reference) = default_branch_alias(repository, &self.git, name)
        {
            return Revision::Reference(reference);
        }
        revision
    }
}

/// Hub clients send an implicit "main" even when the configured branch is
/// different. A real main branch still resolves normally.
pub(crate) fn default_branch_alias(
    repository: &Repository,
    git: &RemoteGitRepository,
    requested: &str,
) -> Option<String> {
    (requested == "main"
        && repository.config.default_branch != "main"
        && git.refs().find("refs/heads/main").is_none())
    .then(|| format!("refs/heads/{}", repository.config.default_branch))
}

impl Hub {
    pub(super) async fn pin(
        &self,
        repository: &Repository,
        kind: OperationKind,
    ) -> Result<Pinned, HubError> {
        let cancellation = self.server.cancellation.child_token();
        let guard = cancellation.clone().drop_guard();
        // Revalidation observes the latest publication, so a read follows
        // every write that completed before it.
        let git = repository
            .revalidate(&self.server, &cancellation)
            .await
            .map_err(HubError::service)?
            .git;
        let operation = git
            .operation(kind, &cancellation)
            .await
            .map_err(HubError::read)?;
        Ok(Pinned {
            git,
            operation,
            _cancel_on_drop: guard,
        })
    }
}

pub(super) fn revision(value: &str) -> Result<Revision, HubError> {
    Revision::parse(value).map_err(|_| HubError::revision_not_found())
}

/// Request flags the Hub client sends as `true` or `false`.
pub(super) fn flag(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1")
}

pub(super) async fn whoami(
    State(hub): State<Hub>,
    Caller(principal): Caller,
) -> Result<Json<Value>, HubError> {
    let (login, name) = hub.login(&principal).await?;
    Ok(Json(json!({
        "type": "user",
        "id": login,
        "name": login,
        "fullname": name,
        "orgs": [],
        "auth": {
            "type": "access_token",
            "accessToken": {"displayName": "Crab personal access token", "role": "write"},
        },
    })))
}

impl Hub {
    /// The caller's account handle, which names its personal repositories,
    /// and display name.
    pub(super) async fn login(&self, principal: &Principal) -> Result<(String, String), HubError> {
        let unauthenticated = || {
            HubError::new(
                StatusCode::UNAUTHORIZED,
                "Invalid credentials in Authorization header",
            )
        };
        if principal.is_local() {
            return Ok((
                crate::catalog::LOCAL_NAMESPACE.to_owned(),
                "Local operator".to_owned(),
            ));
        }
        let identity = principal
            .identity()
            .filter(|_| principal.is_user())
            .ok_or_else(unauthenticated)?;
        let key = IdentityKey {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
        };
        let cells = self.server.cells().ok_or_else(HubError::unavailable)?;
        let profile = cells
            .query::<crate::cells::directory::GetOwnProfile>(Address::Directory, None, key.clone())
            .await
            .map_err(|_| HubError::unavailable())?
            .output;
        let login = profile
            .as_ref()
            .map(|profile| profile.handle.clone())
            .filter(|handle| crate::catalog::valid_account_namespace(handle))
            .unwrap_or_else(|| crate::catalog::personal_namespace(&key.issuer, &key.subject));
        Ok((login, profile.map_or(identity.name, |profile| profile.name)))
    }
}

#[derive(Deserialize)]
pub(super) struct InfoQuery {
    blobs: Option<String>,
}

pub(super) async fn repository(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    Query(query): Query<InfoQuery>,
) -> Result<Json<Value>, HubError> {
    info(&hub, &principal, &kind, &owner, &name, None, &query).await
}

pub(super) async fn repository_at(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision)): Path<(String, String, String, String)>,
    Query(query): Query<InfoQuery>,
) -> Result<Json<Value>, HubError> {
    info(
        &hub,
        &principal,
        &kind,
        &owner,
        &name,
        Some(&revision),
        &query,
    )
    .await
}

/// Repository information with every file at the revision. Without a
/// revision, an empty model or Space can answer without a commit.
async fn info(
    hub: &Hub,
    principal: &Principal,
    kind: &str,
    owner: &str,
    name: &str,
    requested: Option<&str>,
    query: &InfoQuery,
) -> Result<Json<Value>, HubError> {
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let (repository, reader) = hub.admit(principal, kind, owner, name).await?;
    let revision = super::pulls::revision(hub, &repository, requested.unwrap_or("main")).await?;
    let blobs = flag(query.blobs.as_deref());
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        // A repository provisioned outside the Hub can still have an unborn branch.
        if requested.is_none() && pinned.git.refs().entries.is_empty() {
            return Ok(None);
        }
        let snapshot = pinned.git.snapshot(&revision, &pinned.operation).await?;
        let commit = snapshot.commit(&pinned.operation).await?;
        let mut entries = snapshot
            .list_tree_recursive(&GitPath::root(), &pinned.operation)
            .await?;
        entries.retain(|entry| entry.kind == EntryKind::Blob);
        entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
        // Discovery reads README.md once and lists trees this listing
        // already loaded, so the card adds at most the README blob reads.
        let card = if kind == "datasets" {
            let card = crate::api::datasets::card(&snapshot, &pinned.operation).await;
            let paths: Vec<_> = entries
                .iter()
                .filter_map(|entry| std::str::from_utf8(entry.path.as_bytes()).ok())
                .collect();
            Some(card.map(|card| dataset_card(&card, &paths)))
        } else {
            None
        };
        let siblings = if blobs {
            describe_all(&snapshot, &entries, &pinned.operation)
                .await?
                .iter()
                .map(File::sibling)
                .collect()
        } else {
            entries
                .iter()
                .filter_map(|entry| std::str::from_utf8(entry.path.as_bytes()).ok())
                .map(|path| json!({"rfilename": path}))
                .collect::<Vec<_>>()
        };
        Ok(Some((
            snapshot.commit_oid(),
            commit.committer.seconds,
            siblings,
            card,
        )))
    }
    .await;
    let read = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    // Datasets calls create_repo only after a missing-repository response.
    // An authorized writer can then complete native initial publication.
    if kind == "datasets" && read.is_none() && reader.can_write(repository.id) {
        return Err(HubError::repository_not_found());
    }
    let id = format!("{owner}/{name}");
    let mut value = json!({
        "_id": repository.id,
        "id": id,
        "author": owner,
        "private": !reader.reads_public(repository.id),
        "disabled": false,
        "gated": false,
        "downloads": 0,
        "likes": 0,
        "tags": [],
        "xetEnabled": true,
        "sha": Value::Null,
        "siblings": [],
    });
    if kind == "models" {
        value["modelId"] = json!(id);
    }
    if let Some((commit, seconds, siblings, card)) = read {
        value["sha"] = json!(commit.to_string());
        value["lastModified"] = json!(timestamp(seconds));
        value["siblings"] = Value::Array(siblings);
        if let Some(card) = card {
            let (card_data, tags) =
                card.map_err(|problem| HubError::from_response(&problem.into_response()))?;
            if let Some(card_data) = card_data {
                value["cardData"] = Value::Object(card_data);
            }
            value["tags"] = json!(tags);
        }
    }
    Ok(Json(value))
}

/// A dataset's `cardData`, omitted when its YAML header does not parse,
/// and its Hub `tags`.
fn dataset_card(
    card: &crate::api::datasets::Card,
    paths: &[&str],
) -> (Option<serde_json::Map<String, Value>>, Vec<String>) {
    let card_data = card.readme.as_deref().and_then(super::card::card_data);
    let tags = super::card::tags(card_data.as_ref(), card.builders.as_deref(), paths);
    (card_data, tags)
}

/// A dataset listing order. Download, like and trending counters are always
/// 0 here, so those sorts tie on every dataset and fall back to the id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListSort {
    Id,
    Counter,
    Created,
    Modified,
}

/// A dataset's place in a listing: its sort time, then `owner/name`.
struct ListKey {
    time: Option<u64>,
    address: String,
}

/// A Hub listing, optionally narrowed to resolved dataset metadata.
struct Listing {
    filters: Vec<String>,
    metadata: bool,
    search: Vec<String>,
    author: Option<String>,
    gated: bool,
    sort: ListSort,
    descending: bool,
    limit: usize,
    after: Option<ListKey>,
}

impl Listing {
    fn parse(query: &str) -> Result<Self, HubError> {
        let invalid = |message: &str| HubError::bad_request(message);
        let mut listing = Self {
            filters: Vec::new(),
            metadata: false,
            search: Vec::new(),
            author: None,
            gated: false,
            sort: ListSort::Id,
            descending: false,
            limit: PAGE_ENTRIES,
            after: None,
        };
        let (mut direction, mut cursor) = (None, None);
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "filter" => {
                    let Some((group, label)) = value.split_once(':') else {
                        return Err(invalid(
                            "Use a qualified dataset filter such as language:fr",
                        ));
                    };
                    if listing.filters.len() >= 16
                        || value.len() > 128
                        || label.trim().is_empty()
                        || value.chars().any(char::is_control)
                        || !matches!(
                            group,
                            "language"
                                | "task_categories"
                                | "license"
                                | "size_categories"
                                | "modality"
                                | "format"
                        )
                    {
                        return Err(invalid("Unsupported dataset filter or too many filters"));
                    }
                    listing.filters.push(value.into_owned());
                    listing.metadata = true;
                }
                "expand" if matches!(value.as_ref(), "tags" | "sha") => listing.metadata = true,
                "expand" | "full" => return Err(invalid("Use expand=tags or expand=sha")),
                "search" | "author"
                    if value.chars().count() > 200 || value.contains(char::is_control) =>
                {
                    return Err(invalid("Search for at most 200 printable characters"));
                }
                "search" if listing.search.len() == 8 => {
                    return Err(invalid("Search for at most 8 terms"));
                }
                "search" => listing.search.push(value.to_lowercase()),
                "author" => listing.author = Some(value.into_owned()),
                "gated" => listing.gated = flag(Some(&value)),
                "sort" => {
                    listing.sort = match value.as_ref() {
                        "id" => ListSort::Id,
                        "downloads" | "likes" | "trendingScore" => ListSort::Counter,
                        "createdAt" => ListSort::Created,
                        "lastModified" => ListSort::Modified,
                        _ => {
                            return Err(invalid(
                                "Sort by id, createdAt, lastModified, downloads, likes or trendingScore",
                            ));
                        }
                    }
                }
                "direction" => direction = Some(value == "-1"),
                "limit" => {
                    listing.limit = value
                        .parse::<usize>()
                        .ok()
                        .filter(|limit| *limit > 0)
                        .ok_or_else(|| invalid("The limit must be a positive integer"))?
                        .min(PAGE_ENTRIES);
                }
                "cursor" => cursor = Some(value.into_owned()),
                _ => {}
            }
        }
        // The Hub ranks by date or counter newest and highest first; huggingface_hub
        // no longer sends `direction`, so only an explicit one changes that.
        listing.descending = direction.unwrap_or(listing.sort != ListSort::Id);
        listing.after = cursor.map(|cursor| listing.decode(&cursor)).transpose()?;
        Ok(listing)
    }

    /// Whether a repository's address matches the search and author.
    fn selects(&self, repository: &Repository) -> bool {
        let owner = &repository.config.owner;
        let address = format!("{owner}/{}", repository.config.name).to_lowercase();
        self.author
            .as_ref()
            .is_none_or(|author| author.eq_ignore_ascii_case(owner))
            && self.search.iter().all(|term| address.contains(term))
    }

    fn key(&self, visible: &crate::api::catalog::VisibleRepository) -> ListKey {
        let repository = &visible.repository;
        let time = match self.sort {
            ListSort::Id | ListSort::Counter => None,
            ListSort::Created => repository.created_at_ms,
            // The catalog's update time, as the browser's `sort:updated`; the
            // head commit's time would cost a Git read per repository.
            ListSort::Modified => visible.metadata_updated_at_ms.or(repository.created_at_ms),
        };
        ListKey {
            time,
            address: format!("{}/{}", repository.config.owner, repository.config.name),
        }
    }

    /// Orders two keys. Addresses are unique, so the order is total and a
    /// cursor at one key continues with exactly the keys after it.
    fn order(&self, left: &ListKey, right: &ListKey) -> std::cmp::Ordering {
        let time = left.time.cmp(&right.time);
        let address = left.address.cmp(&right.address);
        match (self.descending, self.sort) {
            (false, _) => time.then(address),
            (true, ListSort::Id) => time.then(address.reverse()),
            (true, _) => time.reverse().then(address),
        }
    }

    /// Ties a cursor to its order, so a cursor from another order is refused
    /// instead of skipping or repeating datasets.
    fn tag(&self) -> String {
        let sort = match self.sort {
            ListSort::Id => "id",
            ListSort::Counter => "counter",
            ListSort::Created => "created",
            ListSort::Modified => "modified",
        };
        format!("{sort}{}", if self.descending { '-' } else { '+' })
    }

    fn encode(&self, key: &ListKey) -> String {
        use base64::Engine as _;
        let time = key.time.map(|time| time.to_string()).unwrap_or_default();
        let plain = format!("{}:{time}:{}", self.tag(), key.address);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(plain)
    }

    fn decode(&self, cursor: &str) -> Result<ListKey, HubError> {
        use base64::Engine as _;
        let invalid = || HubError::bad_request("The listing cursor is invalid");
        if cursor.len() > 512 {
            return Err(invalid());
        }
        let plain = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(cursor)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(invalid)?;
        let mut parts = plain.splitn(3, ':');
        let (Some(tag), Some(time), Some(address)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        if tag != self.tag() || !address.contains('/') {
            return Err(invalid());
        }
        let time = match time {
            "" => None,
            time => Some(time.parse().map_err(|_| invalid())?),
        };
        Ok(ListKey {
            time,
            address: address.to_owned(),
        })
    }
}

/// Plain listings include empty upload destinations. Metadata requests
/// require resolved datasets and use the browser discovery index. The
/// next page's URL repeats the request with a cursor in a `Link` header,
/// because `huggingface_hub` follows it without resending parameters.
pub(super) async fn list_datasets(
    State(hub): State<Hub>,
    Caller(mut reader): Caller,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, HubError> {
    let query = uri.query().unwrap_or_default();
    let listing = Listing::parse(query)?;
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    // No Crab dataset is gated.
    let visible = if listing.gated {
        Vec::new()
    } else {
        reader.allow_public_reads();
        crate::api::catalog::visible_matching(&hub.server, &reader, None, |repository| {
            listing.selects(repository)
        })
        .await
        .map_err(|error| HubError::from_response(&error.into_response()))?
    };
    let mut rows: Vec<_> = visible
        .iter()
        .map(|visible| (listing.key(visible), visible))
        .filter(|(key, _)| {
            listing
                .after
                .as_ref()
                .is_none_or(|after| listing.order(key, after).is_gt())
        })
        .collect();
    rows.sort_by(|left, right| listing.order(&left.0, &right.0));
    let mut continuation = None;
    let metadata = if listing.metadata {
        let candidates = rows.iter().map(|(_, row)| row.repository.clone()).collect();
        let checked = crate::api::datasets::lookup(&hub.server, &reader, candidates)
            .await
            .map_err(|error| HubError::from_response(&error.into_response()))?;
        if checked.unavailable > 0 {
            return Err(HubError::unavailable());
        }
        // A cold window may contain zero matches. Continue from the last
        // examined candidate so the stock paginator still reaches later hits.
        if checked.checked < rows.len() {
            rows.truncate(checked.checked);
            continuation = rows.last().map(|(key, _)| listing.encode(key));
        }
        rows.retain(|(_, row)| {
            checked.items.get(&row.repository.id).is_some_and(|item| {
                listing
                    .filters
                    .iter()
                    .all(|filter| item.tags.contains(filter))
            })
        });
        Some(checked.items)
    } else {
        None
    };
    if rows.len() > listing.limit {
        rows.truncate(listing.limit);
        continuation = rows.last().map(|(key, _)| listing.encode(key));
    }
    let items = rows
        .iter()
        .map(|(key, visible)| {
            let repository = &visible.repository;
            let mut item = json!({
                "_id": repository.id,
                "id": key.address,
                "author": repository.config.owner,
                "private": !visible.principal.reads_public(repository.id),
                "disabled": false,
                "gated": false,
                "downloads": 0,
                "likes": 0,
                "trendingScore": 0,
            });
            if let Some(data) = metadata
                .as_ref()
                .and_then(|items| items.get(&repository.id))
            {
                item["sha"] = json!(data.commit);
                item["tags"] = json!(data.tags);
            }
            if let Some(created) = repository
                .created_at_ms
                .and_then(|ms| i64::try_from(ms / 1000).ok())
                .and_then(timestamp)
            {
                item["createdAt"] = json!(created);
            }
            item
        })
        .collect();
    let mut response = Json(Value::Array(items)).into_response();
    if let Some(cursor) = continuation {
        let mut url = url::Url::parse(&format!("{}{}", hub.base(&headers), uri.path()))
            .map_err(|_| HubError::internal("The next page's address is invalid"))?;
        url.query_pairs_mut()
            .extend_pairs(
                url::form_urlencoded::parse(query.as_bytes()).filter(|(key, _)| key != "cursor"),
            )
            .append_pair("cursor", &cursor);
        if let Ok(value) = HeaderValue::from_str(&format!("<{url}>; rel=\"next\"")) {
            response.headers_mut().insert(header::LINK, value);
        }
    }
    Ok(response)
}

/// A commit time as the Hub writes dates.
pub(super) fn timestamp(seconds: i64) -> Option<String> {
    let time = time::OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    time.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

async fn describe_all(
    snapshot: &RemoteGitSnapshot,
    entries: &[TreeEntry],
    operation: &OperationContext,
) -> crab_remote_git::Result<Vec<File>> {
    // Boxing checks the stream is Send where its lifetimes are concrete;
    // rustc cannot prove it inside the handler futures that await this.
    let described: Vec<Option<File>> = futures_util::stream::iter(entries)
        .map(|entry| describe(snapshot, &entry.path, operation))
        .buffered(DESCRIBE_CONCURRENCY)
        .boxed()
        .try_collect()
        .await?;
    Ok(described.into_iter().flatten().collect())
}

#[derive(Deserialize)]
pub(super) struct TreeQuery {
    recursive: Option<String>,
    expand: Option<String>,
    cursor: Option<String>,
}

pub(super) async fn tree(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision)): Path<(String, String, String, String)>,
    Query(query): Query<TreeQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, HubError> {
    let listing = format!("{}{}", hub.base(&headers), uri.path());
    let address = (kind, owner, name, revision, String::new());
    list(&hub, &principal, address, &query, &listing).await
}

pub(super) async fn tree_at(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision, path)): Path<(String, String, String, String, String)>,
    Query(query): Query<TreeQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, HubError> {
    let listing = format!("{}{}", hub.base(&headers), uri.path());
    list(
        &hub,
        &principal,
        (kind, owner, name, revision, path),
        &query,
        &listing,
    )
    .await
}

/// Lists a folder's files and folders, or every entry beneath it, a page at
/// a time in path order. The next page's URL, `listing` with a cursor,
/// travels in a `Link` header.
async fn list(
    hub: &Hub,
    principal: &Principal,
    (kind, owner, name, revision_name, path): (String, String, String, String, String),
    query: &TreeQuery,
    listing: &str,
) -> Result<Response, HubError> {
    let recursive = flag(query.recursive.as_deref());
    let after = query.cursor.as_deref().map(str::as_bytes);
    if super::convert::is_revision(&kind, &revision_name) {
        let address = (owner.as_str(), name.as_str());
        let revision = super::convert::pinned(&revision_name);
        let (items, next) =
            super::convert::tree(hub, principal, address, revision, &path, recursive, after)
                .await?;
        return paged(items, next, query, listing);
    }
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let (repository, _) = hub.admit(principal, &kind, &owner, &name).await?;
    let revision = super::pulls::revision(hub, &repository, &revision_name).await?;
    let folder = GitPath::new(Bytes::from(path.trim_matches('/').to_owned()))
        .map_err(|_| HubError::entry_not_found())?;
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        let snapshot = pinned.git.snapshot(&revision, &pinned.operation).await?;
        let mut entries = if recursive {
            snapshot
                .list_tree_recursive(&folder, &pinned.operation)
                .await?
        } else {
            children(&snapshot, &folder, &pinned.operation).await?
        };
        entries.retain(|entry| {
            matches!(entry.kind, EntryKind::Blob | EntryKind::Tree)
                && after.is_none_or(|after| entry.path.as_bytes() > after)
        });
        entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
        let more = entries.len() > PAGE_ENTRIES;
        entries.truncate(PAGE_ENTRIES);
        let blobs: Vec<_> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Blob)
            .cloned()
            .collect();
        let mut files = describe_all(&snapshot, &blobs, &pinned.operation)
            .await?
            .into_iter()
            .peekable();
        let mut items = Vec::with_capacity(entries.len());
        for entry in &entries {
            if entry.kind == EntryKind::Tree {
                items.extend(directory_json(entry));
            } else if let Some(file) =
                files.next_if(|file| file.path.as_bytes() == entry.path.as_bytes())
            {
                items.push(file.json());
            }
        }
        let next = more
            .then(|| entries.last().map(|entry| entry.path.as_bytes().to_vec()))
            .flatten();
        Ok((items, next))
    }
    .await;
    let (items, next) = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    paged(items, next, query, listing)
}

/// A listing page, with the next page's URL in a `Link` header.
fn paged(
    items: Vec<Value>,
    next: Option<Vec<u8>>,
    query: &TreeQuery,
    listing: &str,
) -> Result<Response, HubError> {
    let recursive = flag(query.recursive.as_deref());
    let mut response = Json(Value::Array(items)).into_response();
    if let Some(next) = next {
        let mut url = url::Url::parse(listing)
            .map_err(|_| HubError::internal("The next page's address is invalid"))?;
        url.query_pairs_mut()
            .append_pair("recursive", if recursive { "true" } else { "false" })
            .append_pair(
                "expand",
                if flag(query.expand.as_deref()) {
                    "true"
                } else {
                    "false"
                },
            )
            .append_pair("cursor", &String::from_utf8_lossy(&next));
        if let Ok(value) = HeaderValue::from_str(&format!("<{url}>; rel=\"next\"")) {
            response.headers_mut().insert(header::LINK, value);
        }
    }
    Ok(response)
}

/// A folder's immediate children.
async fn children(
    snapshot: &RemoteGitSnapshot,
    folder: &GitPath,
    operation: &OperationContext,
) -> crab_remote_git::Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    let mut after = None;
    loop {
        let page = snapshot
            .list_directory(folder, &PageRequest::new(DIRECTORY_PAGE, after)?, operation)
            .await?;
        entries.extend(page.items);
        match page.next {
            Some(next) => after = Some(next),
            None => return Ok(entries),
        }
    }
}

/// The files and folders at the requested paths; missing paths are left out.
pub(super) async fn paths_info(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision_name)): Path<(String, String, String, String)>,
    body: Bytes,
) -> Result<Json<Value>, HubError> {
    let mut paths = Vec::new();
    for (key, value) in url::form_urlencoded::parse(&body) {
        if key == "paths" {
            if paths.len() == PAGE_ENTRIES {
                return Err(HubError::bad_request("Too many paths in one request"));
            }
            paths.push(value.trim_matches('/').to_owned());
        }
    }
    if super::convert::is_revision(&kind, &revision_name) {
        let address = (owner.as_str(), name.as_str());
        let revision = super::convert::pinned(&revision_name);
        let items = super::convert::paths_info(&hub, &principal, address, revision, &paths).await?;
        return Ok(Json(Value::Array(items)));
    }
    let admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let (repository, reader) = hub.admit(&principal, &kind, &owner, &name).await?;
    let revision = super::pulls::revision(&hub, &repository, &revision_name).await?;
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        let snapshot = pinned.git.snapshot(&revision, &pinned.operation).await?;
        let mut items = Vec::new();
        for path in paths {
            let Ok(path) = GitPath::new(Bytes::from(path)) else {
                continue;
            };
            let entry = match snapshot.entry(&path, &pinned.operation).await {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(error)
                    if matches!(
                        shared_cause(&error),
                        crab_remote_git::Error::PathNotFound
                            | crab_remote_git::Error::PathComponentNotTree { .. }
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            match entry.kind {
                EntryKind::Tree => items.extend(directory_json(&entry).map(|value| (value, None))),
                EntryKind::Blob => {
                    if let Some(file) = describe(&snapshot, &path, &pinned.operation).await? {
                        let copy = match file.stored {
                            Stored::Crab { hash, pointer_size } => {
                                Some((hash, file.size, pointer_size, path))
                            }
                            _ => None,
                        };
                        items.push((file.json(), copy));
                    }
                }
                EntryKind::Symlink | EntryKind::Submodule => {}
            }
        }
        Ok((snapshot.commit_oid(), items))
    }
    .await;
    let (commit, items) = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    let hashes = items
        .iter()
        .filter_map(|(_, copy)| copy.as_ref().map(|(hash, _, _, _)| *hash))
        .collect();
    let mut identities = super::dedup::file_identities(&hub.server, repository.id, hashes).await;
    drop(admission);
    if hub.server.cells().is_some()
        && reader
            .personal_token()
            .is_some_and(|token| token.has(Scope::Repo))
    {
        let mut remaining = IDENTITY_BACKFILL_BYTES;
        let _ = tokio::time::timeout(IDENTITY_BACKFILL_TIME, async {
            for (_, copy) in &items {
                let Some((hash, size, _, path)) = copy else { continue };
                if identities.contains_key(hash) || *size > remaining {
                    continue;
                }
                remaining -= *size;
                match verify_identity(&hub, &reader, &repository, commit, path, *hash, *size).await {
                    Ok(identity) => {
                        identities.insert(*hash, identity);
                    }
                    Err(error) => {
                        tracing::debug!(repository = %repository.id, status = %error.status, "Hub identity backfill failed");
                    }
                }
            }
        }).await;
    }
    let items = items.into_iter().map(|(mut item, copy)| {
        if let Some((hash, size, pointer_size, _)) = copy
            && let Some(verified) = identities.get(&hash).filter(|item| item.size == size)
        {
            item["lfs"] = json!({"oid": hex(&verified.sha256), "size": size, "pointerSize": pointer_size});
        }
        item
    }).collect();
    Ok(Json(Value::Array(items)))
}

async fn verify_identity(
    hub: &Hub,
    reader: &Principal,
    repository: &Repository,
    commit: ObjectId,
    path: &GitPath,
    hash: [u8; 32],
    size: u64,
) -> Result<FileIdentity, HubError> {
    let response = artifact_content::stored_content(
        &hub.server,
        reader,
        repository,
        StoredKind::Crab,
        &Revision::Commit(commit),
        path,
        artifact_content::ContentRequest::immediate(Method::GET, &HeaderMap::new()),
    )
    .await
    .map_err(|error| HubError::from_response(&error.into_response()))?;
    if response.status() != StatusCode::OK {
        return Err(HubError::from_response(&response));
    }
    let mut body = response.into_body().into_data_stream();
    let mut remaining = size;
    let mut digest = Sha256::new();
    while let Some(bytes) = body
        .try_next()
        .await
        .map_err(|_| HubError::internal("The verified file could not be read"))?
    {
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| HubError::internal("The verified file has an invalid size"))?;
        digest.update(&bytes);
    }
    if remaining != 0 {
        return Err(HubError::internal("The verified file is incomplete"));
    }
    let identity = FileIdentity {
        hash,
        sha256: digest.finalize().into(),
        size,
    };
    super::dedup::remember_identity(&hub.server, repository.id, identity).await?;
    Ok(identity)
}

/// A `resolve` URL's repository, revision, and file.
struct Resolved {
    kind: &'static str,
    owner: String,
    name: String,
    revision: String,
    path: String,
}

/// Parses `/{owner}/{name}/resolve/{revision}/{path}` and its `datasets/`
/// and `spaces/` forms. The revision is one escaped segment.
fn resolved(path: &str) -> Option<Resolved> {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let (kind, rest) = match segments.as_slice() {
        [prefix @ ("datasets" | "spaces"), _, _, "resolve", ..] => (
            if *prefix == "datasets" {
                "datasets"
            } else {
                "spaces"
            },
            &segments[1..],
        ),
        [_, _, "resolve", ..] => ("models", &segments[..]),
        _ => return None,
    };
    let decode = |segment: &str| {
        urlencoding::decode(segment)
            .ok()
            .map(|value| value.into_owned())
    };
    let [owner, name, _, revision, path @ ..] = rest else {
        return None;
    };
    let path = path
        .iter()
        .map(|segment| decode(segment))
        .collect::<Option<Vec<_>>>()?;
    Some(Resolved {
        kind,
        owner: decode(owner)?,
        name: decode(name)?,
        revision: decode(revision)?,
        path: path.join("/"),
    })
}

/// Serves `HEAD` and `GET` on `resolve` URLs, and answers unknown routes.
pub(super) async fn resolve(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    request: Request,
) -> Result<Response, HubError> {
    let Some(address) = resolved(request.uri().path()) else {
        return Err(HubError::not_found());
    };
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return Err(HubError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method not allowed",
        ));
    }
    let headers = request.headers().clone();
    if super::convert::is_revision(address.kind, &address.revision) {
        let repository = (address.owner.as_str(), address.name.as_str());
        let path = address.path.as_str();
        let request = (path, &method, &headers);
        let revision = super::convert::pinned(&address.revision);
        return super::convert::download(&hub, &principal, repository, revision, request).await;
    }
    let admission = if method == Method::HEAD {
        read_admission::acquire_metadata(&hub.server)
    } else {
        read_admission::acquire_bulk(&hub.server)
    }
    .map_err(|_| HubError::unavailable())?;
    let (repository, reader) = hub
        .admit(&principal, address.kind, &address.owner, &address.name)
        .await?;
    let revision = super::pulls::revision(&hub, &repository, &address.revision).await?;
    let path =
        GitPath::new(Bytes::from(address.path.clone())).map_err(|_| HubError::entry_not_found())?;
    let pinned = hub.pin(&repository, OperationKind::Content).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        let snapshot = pinned.git.snapshot(&revision, &pinned.operation).await?;
        let Some(file) = describe(&snapshot, &path, &pinned.operation).await? else {
            return Err(crab_remote_git::Error::PathNotFound);
        };
        let content = match (&file.stored, &method) {
            (Stored::Git, &Method::GET) => {
                Some(snapshot.read_blob(&path, &pinned.operation).await?.bytes)
            }
            _ => None,
        };
        Ok((snapshot.commit_oid(), file, content))
    }
    .await;
    let (commit, file, content) = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    let etag = file.etag();
    let mut response = match (content, &file.stored, method == Method::HEAD) {
        (_, _, true) => Body::empty().into_response(),
        (Some(bytes), _, false) => {
            read_admission::retain(blob_response(&headers, bytes, &etag), admission)
        }
        (None, stored, false) => {
            drop(admission);
            let kind = match stored {
                Stored::Crab { .. } => StoredKind::Crab,
                _ => StoredKind::Lfs,
            };
            artifact_content::stored_content(
                &hub.server,
                &reader,
                &repository,
                kind,
                &Revision::Commit(commit),
                &path,
                artifact_content::ContentRequest::immediate(Method::GET, &headers),
            )
            .await
            .map_err(|error| HubError::from_response(&error.into_response()))?
        }
    };
    if !response.status().is_success() {
        return Err(HubError::from_response(&response));
    }
    let quoted = format!("\"{etag}\"");
    let mut described = vec![
        (HeaderName::from_static("x-repo-commit"), commit.to_string()),
        (header::ETAG, quoted.clone()),
        (HeaderName::from_static("x-linked-etag"), quoted),
        (
            HeaderName::from_static("x-linked-size"),
            file.size.to_string(),
        ),
        (header::ACCEPT_RANGES, "bytes".to_owned()),
    ];
    if let Stored::Crab { hash, .. } = &file.stored {
        let refresh = format!(
            "{}/api/{}/{}/{}/xet-read-token/{commit}",
            hub.base(&headers),
            address.kind,
            address.owner,
            address.name,
        );
        described.push((HeaderName::from_static("x-xet-hash"), xet_hash(hash)));
        described.push((header::LINK, format!("<{refresh}>; rel=\"xet-auth\"")));
    }
    for (name, value) in described {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    if method == Method::HEAD {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(file.size));
    }
    Ok(response)
}

/// A Git blob's bytes, or the one range a request names.
pub(super) fn blob_response(headers: &HeaderMap, bytes: Bytes, etag: &str) -> Response {
    let size = bytes.len() as u64;
    let range: Option<Range<u64>> = match crate::git::lfs::requested_range(headers, size, etag) {
        Ok(range) => range,
        Err(_) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response();
        }
    };
    let Some(range) = range else {
        return bytes.into_response();
    };
    let (Ok(start), Ok(end)) = (usize::try_from(range.start), usize::try_from(range.end)) else {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    };
    let body = bytes.slice(start..end);
    (
        StatusCode::PARTIAL_CONTENT,
        [(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{size}", range.start, range.end - 1),
        )],
        body,
    )
        .into_response()
}
