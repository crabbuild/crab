//! The Xet CAS protocol for Crab files.
//!
//! Hub clients exchange their credential for a short-lived CAS token, then
//! call this repository's CAS at `/xet/{id}`. A reconstruction answers a Crab
//! file's terms from its shard and xorbs and retains them while the signed
//! chunk URLs it returns stay valid; a chunk URL serves Crab xorb chunks in
//! Xet's frame format. Uploaded xorbs and shards wait in object storage for
//! the commit that names their files, and a sweep removes those no commit
//! claimed.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use crab_metadata::capsule_protocol::MAX_CATALOG_BYTES;
use crab_storage::{StorageError, Store};
use crab_xet::{
    hash::{MerkleHash, compute_data_hash},
    shard::{FileDataSequenceEntry, ShardReader},
    xorb::{
        format::{ChunkMeta, FOOTER_SIZE},
        frames, parser,
    },
};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::{Caller, Hub, HubError};
use crate::{
    api::{ApiError, artifact_content::Capture, read_admission},
    auth::Principal,
    repository::Repository,
    server::http::owner::Admission,
};

/// How long CAS tokens and chunk URLs stay valid, and how long a
/// reconstruction retains the content its chunk URLs name.
const GRANT_SECONDS: u64 = 300;
/// The xorb tail read at once, which holds the chunk metadata of most xorbs.
const TAIL_BYTES: u64 = 256 * 1024;
/// Memory for verified chunk metadata and shards; both are immutable.
const CHUNK_CACHE_BYTES: u64 = 32 * 1024 * 1024;
const SHARD_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Content-addressed objects kept in memory once verified. They never
/// change, so a request that authorizes a hash may reuse another's read.
struct Cache<V> {
    entries: Mutex<VecDeque<(String, V, u64)>>,
    budget: u64,
}

impl<V: Clone> Cache<V> {
    fn new(budget: u64) -> Self {
        Self {
            entries: Mutex::default(),
            budget,
        }
    }

    fn get(&self, key: &str) -> Option<V> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let index = entries.iter().position(|(cached, ..)| cached == key)?;
        let entry = entries.remove(index)?;
        let value = entry.1.clone();
        entries.push_back(entry);
        Some(value)
    }

    fn insert(&self, key: String, value: V, weight: u64) {
        if weight > self.budget {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|(cached, ..)| *cached != key);
        entries.push_back((key, value, weight));
        let mut total: u64 = entries.iter().map(|(.., weight)| weight).sum();
        while total > self.budget {
            let Some((.., weight)) = entries.pop_front() else {
                break;
            };
            total -= weight;
        }
    }
}

/// Verified reads the CAS routes share.
pub(super) struct Cas {
    chunks: Cache<Arc<[ChunkMeta]>>,
    shards: Cache<Arc<ShardReader>>,
}

impl Default for Cas {
    fn default() -> Self {
        Self {
            chunks: Cache::new(CHUNK_CACHE_BYTES),
            shards: Cache::new(SHARD_CACHE_BYTES),
        }
    }
}

pub(super) fn routes() -> Router<Hub> {
    Router::new()
        .route(
            "/xet/{repository}/v1/reconstructions/{file}",
            get(reconstruction),
        )
        .route("/xet/{repository}/chunks/{xorb}/{first}/{end}", get(chunks))
        // Version 2 routes, xorb grants, and global deduplication are not
        // served: clients fall back to version 1 on 404 and upload every
        // xorb. These routes never take a Hub credential.
        .route("/xet/{repository}/{*rest}", any(absent))
}

async fn absent() -> HubError {
    HubError::not_found()
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn signing_key(hub: &Hub) -> Result<&[u8; 32], HubError> {
    hub.server
        .auth
        .as_ref()
        .and_then(|auth| auth.xet_key())
        .ok_or_else(HubError::unavailable)
}

/// A keyed BLAKE3 MAC over length-prefixed fields.
fn mac(key: &[u8; 32], fields: &[&[u8]]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_keyed(key);
    for field in fields {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    hasher.finalize()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Read,
    Write,
}

impl Scope {
    fn tag(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    fn mac(self, key: &[u8; 32], repository: Uuid, grant: Grant) -> blake3::Hash {
        mac(
            key,
            &[
                b"cas token v2",
                self.tag().as_bytes(),
                repository.as_bytes(),
                grant.credential.as_bytes(),
                &grant.expires.to_le_bytes(),
            ],
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Grant {
    credential: Uuid,
    expires: u64,
}

impl Grant {
    async fn admit(
        self,
        hub: &Hub,
        repository: &Repository,
        owner: Option<Arc<Admission>>,
        denied: fn() -> HubError,
    ) -> Result<Principal, HubError> {
        let principal = if self.credential.is_nil() {
            Principal::anonymous()
        } else {
            let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
            auth.personal_token_grant(self.credential)
                .await
                .map_err(|error| HubError::from_response(&error.into_response()))?
                .ok_or_else(denied)?
        };
        let principal = principal.with_repository_owner(owner);
        hub.admit_repository(&principal, repository)
            .await
            .map_err(|error| {
                if error.status == StatusCode::NOT_FOUND {
                    denied()
                } else {
                    error
                }
            })
    }
}

/// Admits a CAS request against its issuing credential and current repository permissions.
pub(super) async fn authorize(
    hub: &Hub,
    headers: &HeaderMap,
    id: Uuid,
    owner: Option<Arc<Admission>>,
    needed: Scope,
) -> Result<(Arc<Repository>, Grant), HubError> {
    let key = signing_key(hub)?;
    let denied = || {
        HubError::new(
            StatusCode::UNAUTHORIZED,
            "The Xet grant is invalid, expired, or revoked",
        )
    };
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| token.len() <= 256)
        .ok_or_else(denied)?;
    let fields: Vec<&str> = token.split('.').collect();
    let [scope, address, credential, expires, given] = fields.as_slice() else {
        return Err(denied());
    };
    let scope = match *scope {
        "read" => Scope::Read,
        "write" => Scope::Write,
        _ => return Err(denied()),
    };
    let grant = Grant {
        credential: Uuid::try_parse(credential).map_err(|_| denied())?,
        expires: expires.parse().map_err(|_| denied())?,
    };
    let given = blake3::Hash::from_hex(given).map_err(|_| denied())?;
    // blake3::Hash compares in constant time.
    if Uuid::try_parse(address).ok() != Some(id)
        || grant.expires <= now()
        || given != scope.mac(key, id, grant)
    {
        return Err(denied());
    }
    let repository = repository(hub, id)?;
    let principal = grant.admit(hub, &repository, owner, denied).await?;
    if needed == Scope::Write {
        if scope != Scope::Write || !principal.can_write(repository.id) {
            return Err(HubError::new(
                StatusCode::FORBIDDEN,
                "This Xet grant cannot upload",
            ));
        }
        ensure_writable(hub, &repository).await?;
    }
    Ok((repository, grant))
}

async fn ensure_writable(hub: &Hub, repository: &Repository) -> Result<(), HubError> {
    let settings = crate::repository::settings::load_lifecycle(&hub.server, repository)
        .await
        .map_err(|error| HubError::from_response(&error.into_response()))?;
    if settings.archived {
        return Err(HubError::new(
            StatusCode::FORBIDDEN,
            "This repository is archived",
        ));
    }
    Ok(())
}

/// Issues a CAS token for an admitted caller, in headers and in the body.
fn grant(
    hub: &Hub,
    headers: &HeaderMap,
    repository: Uuid,
    scope: Scope,
    principal: &Principal,
) -> Result<Response, HubError> {
    let key = signing_key(hub)?;
    let limit = now().saturating_add(GRANT_SECONDS);
    let (credential, expires) = principal
        .personal_token()
        .map_or((Uuid::nil(), limit), |token| token.grant_identity());
    let expires = expires.min(limit);
    let grant = Grant {
        credential,
        expires,
    };
    let token = format!(
        "{}.{}.{}.{expires}.{}",
        scope.tag(),
        repository.simple(),
        credential.simple(),
        scope.mac(key, repository, grant).to_hex()
    );
    let cas = format!("{}/xet/{repository}", hub.base(headers));
    let mut response =
        Json(json!({"casUrl": cas, "accessToken": token, "exp": expires})).into_response();
    for (name, value) in [
        ("x-xet-cas-url", cas),
        ("x-xet-access-token", token),
        ("x-xet-token-expiration", expires.to_string()),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response
                .headers_mut()
                .insert(HeaderName::from_static(name), value);
        }
    }
    Ok(response)
}

pub(super) async fn read_token(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, _revision)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, HubError> {
    let (repository, reader) = hub.admit(&principal, &kind, &owner, &name).await?;
    grant(&hub, &headers, repository.id, Scope::Read, &reader)
}

pub(super) async fn write_token(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, _revision)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, HubError> {
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    ensure_writable(&hub, &repository).await?;
    grant(&hub, &headers, repository.id, Scope::Write, &writer)
}

fn repository(hub: &Hub, id: Uuid) -> Result<Arc<Repository>, HubError> {
    hub.server
        .repositories
        .by_id(id)
        .ok_or_else(HubError::repository_not_found)
}

pub(super) fn file_hash(value: &str) -> Result<MerkleHash, HubError> {
    MerkleHash::from_hex(value).map_err(|_| HubError::bad_request("The hash is invalid"))
}

impl HubError {
    fn content(error: impl Into<crab_read::ReadError>) -> Self {
        Self::from_response(&ApiError::from(error.into()).into_response())
    }

    pub(super) fn storage(error: StorageError) -> Self {
        if matches!(error, StorageError::NotFound { .. }) {
            return Self::entry_not_found();
        }
        tracing::error!(error = %error, "Hugging Face storage request failed");
        Self::internal("A storage request failed")
    }

    fn corrupt(error: crab_xet::error::XetError) -> Self {
        tracing::error!(error = %error, "stored Xet content is corrupt");
        Self::internal("Stored content failed verification")
    }
}

#[derive(Serialize)]
struct ChunkRange {
    start: u32,
    end: u32,
}

#[derive(Serialize)]
struct Term {
    hash: String,
    unpacked_length: u32,
    range: ChunkRange,
}

#[derive(Serialize)]
struct ByteRange {
    start: u64,
    /// Inclusive, as Xet `url_range` values are.
    end: u64,
}

#[derive(Serialize)]
struct Fetch {
    range: ChunkRange,
    url: String,
    url_range: ByteRange,
}

#[derive(Serialize)]
struct Reconstruction {
    offset_into_first_range: u64,
    terms: Vec<Term>,
    fetch_info: BTreeMap<String, Vec<Fetch>>,
}

/// One planned term: its xorb, chunk range, and unpacked bytes.
type PlannedTerm = (MerkleHash, u32, u32, u32);

/// The terms that cover `range` of a file whose segments are `segments`,
/// as Xet's reference server computes them: each segment that overlaps the
/// range contributes the chunks that overlap it, and the first term's
/// leading bytes are skipped with `offset_into_first_range`.
fn plan(
    segments: &[FileDataSequenceEntry],
    chunks: &HashMap<MerkleHash, Arc<[ChunkMeta]>>,
    range: &Range<u64>,
) -> Result<(u64, Vec<PlannedTerm>), HubError> {
    let corrupt = || HubError::internal("A file's recipe does not match its xorbs");
    let mut terms = Vec::new();
    let mut offset = 0;
    let mut position = 0_u64;
    for segment in segments {
        let length = u64::from(segment.unpacked_segment_bytes);
        let (start, end) = (position, position + length);
        position = end;
        if end <= range.start {
            continue;
        }
        if start >= range.end {
            break;
        }
        let metas = chunks.get(&segment.xorb_hash).ok_or_else(corrupt)?;
        let metas = metas
            .get(segment.chunk_index_start as usize..segment.chunk_index_end as usize)
            .filter(|metas| !metas.is_empty())
            .ok_or_else(corrupt)?;
        let lengths: Vec<u64> = metas
            .iter()
            .map(|meta| u64::from(meta.uncompressed_len))
            .collect();
        if lengths.iter().sum::<u64>() != length {
            return Err(corrupt());
        }
        let (mut first, mut last) = (0, lengths.len());
        let (mut head, mut tail) = (start, end);
        while first + 1 < last && head + lengths[first] <= range.start {
            head += lengths[first];
            first += 1;
        }
        while last > first + 1 && tail - lengths[last - 1] >= range.end {
            tail -= lengths[last - 1];
            last -= 1;
        }
        if terms.is_empty() {
            offset = range.start.saturating_sub(head);
        }
        let unpacked = u32::try_from(tail - head).map_err(|_| corrupt())?;
        // The indices lie inside the segment's u32 chunk range.
        let first = segment.chunk_index_start + first as u32;
        let last = segment.chunk_index_start + last as u32;
        terms.push((segment.xorb_hash, first, last, unpacked));
    }
    Ok((offset, terms))
}

/// Merges each xorb's chunk ranges where they touch or overlap.
fn merged(terms: &[PlannedTerm]) -> HashMap<MerkleHash, Vec<(u32, u32)>> {
    let mut ranges: HashMap<MerkleHash, Vec<(u32, u32)>> = HashMap::new();
    for (xorb, first, last, _) in terms {
        ranges.entry(*xorb).or_default().push((*first, *last));
    }
    for list in ranges.values_mut() {
        list.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(list.len());
        for &(first, last) in list.iter() {
            match merged.last_mut() {
                Some(current) if first <= current.1 => current.1 = current.1.max(last),
                _ => merged.push((first, last)),
            }
        }
        *list = merged;
    }
    ranges
}

/// Where chunk `index` of a xorb starts in its Xet frames.
fn framed_offset(metas: &[ChunkMeta], index: usize) -> u64 {
    metas[..index]
        .iter()
        .map(|meta| 8 + u64::from(meta.compressed_len))
        .sum()
}

fn chunk_mac(
    key: &[u8; 32],
    repository: Uuid,
    xorb: &str,
    first: u32,
    end: u32,
    grant: Grant,
) -> blake3::Hash {
    mac(
        key,
        &[
            b"cas chunks v2",
            repository.as_bytes(),
            xorb.as_bytes(),
            &first.to_le_bytes(),
            &end.to_le_bytes(),
            grant.credential.as_bytes(),
            &grant.expires.to_le_bytes(),
        ],
    )
}

/// The terms and signed chunk URLs that reconstruct a Crab file, or the
/// requested range of it.
pub(super) async fn reconstruction(
    State(hub): State<Hub>,
    Path((id, file)): Path<(Uuid, String)>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let (repository, grant) =
        authorize(&hub, &headers, id, owner.map(|value| value.0), Scope::Read).await?;
    let expires = grant.expires;
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let file = file_hash(&file)?;
    let capture = Capture::observe(&hub.server, &repository.layout)
        .await
        .map_err(HubError::content)?;
    let view = repository
        .open_git_view()
        .await
        .map_err(HubError::service)?;
    let lookup = view
        .pointer_catalog_lookup(&repository.layout, MAX_CATALOG_BYTES)
        .map_err(HubError::content)?;
    let key = file.hex();
    let store = repository.layout.store();
    // The file's catalog entry carries its shard and xorb closure, and its
    // absence means this repository never published the file.
    let catalog = lookup
        .files(store, std::slice::from_ref(&key))
        .await
        .map_err(HubError::content)?;
    let entry = catalog
        .files()
        .get(&key)
        .ok_or_else(HubError::entry_not_found)?;
    let size = entry.size();
    let range = match crate::git::lfs::requested_range(&headers, size, "") {
        Ok(range) => range.unwrap_or(0..size),
        Err(_) => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        }
    };
    if range.is_empty() {
        return Ok(Json(Reconstruction {
            offset_into_first_range: 0,
            terms: Vec::new(),
            fetch_info: BTreeMap::new(),
        })
        .into_response());
    }
    let missing = || HubError::internal("A published file's content is missing from its catalog");
    let shard_key = entry.shard_hash();
    let shard_size = catalog
        .shards()
        .get(shard_key)
        .map(|shard| shard.encoded_size())
        .ok_or_else(missing)?;
    let shard = hub
        .cas
        .shard(
            store,
            &file_hash(shard_key)?,
            shard_size,
            &repository.layout.shard_path(shard_key),
        )
        .await?;
    let info = shard
        .get_file_info(&file)
        .map_err(HubError::corrupt)?
        .ok_or_else(missing)?;
    let mut chunks = HashMap::new();
    let mut position = 0;
    for segment in &info.segments {
        let start = position;
        position += u64::from(segment.unpacked_segment_bytes);
        if position <= range.start {
            continue;
        }
        if start >= range.end {
            break;
        }
        if chunks.contains_key(&segment.xorb_hash) {
            continue;
        }
        let xorb = segment.xorb_hash.hex();
        let encoded = catalog
            .xorbs()
            .get(&xorb)
            .map(|xorb| xorb.encoded_size())
            .ok_or_else(missing)?;
        let metas = hub
            .cas
            .chunks(
                store,
                &segment.xorb_hash,
                Some(encoded),
                &repository.layout.xorb_path(&xorb),
            )
            .await?;
        chunks.insert(segment.xorb_hash, metas);
    }
    let (offset, terms) = plan(&info.segments, &chunks, &range)?;
    let key = signing_key(&hub)?;
    let base = hub.base(&headers);
    let mut fetch_info = BTreeMap::new();
    for (xorb, ranges) in merged(&terms) {
        let metas = &chunks[&xorb];
        let name = xorb.hex();
        let fetches = ranges
            .into_iter()
            .map(|(first, end)| {
                let signature = chunk_mac(key, id, &name, first, end, grant).to_hex();
                Fetch {
                    range: ChunkRange { start: first, end },
                    url: format!(
                        "{base}/xet/{id}/chunks/{name}/{first}/{end}?expires={expires}&credential={}&signature={signature}", grant.credential.simple()
                    ),
                    url_range: ByteRange {
                        start: framed_offset(metas, first as usize),
                        end: framed_offset(metas, end as usize) - 1,
                    },
                }
            })
            .collect();
        fetch_info.insert(name, fetches);
    }
    // The chunk URLs outlive this response; retain what they name until they
    // expire, as a download holds its read. Retention shutdown releases the
    // claim even while this task still holds it.
    let retained = capture
        .retain(&repository.layout, &view, &lookup)
        .await
        .map_err(HubError::content)?;
    let shutdown = hub.server.cancellation.clone();
    let remaining = Duration::from_secs(expires.saturating_sub(now()));
    tokio::spawn(async move {
        let _retained = retained;
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = tokio::time::sleep(remaining) => {}
        }
    });
    Ok(Json(Reconstruction {
        offset_into_first_range: offset,
        terms: terms
            .into_iter()
            .map(|(xorb, start, end, unpacked)| Term {
                hash: xorb.hex(),
                unpacked_length: unpacked,
                range: ChunkRange { start, end },
            })
            .collect(),
        fetch_info,
    })
    .into_response())
}

#[derive(Deserialize)]
pub(super) struct Signed {
    expires: u64,
    credential: String,
    signature: String,
}

/// Serves chunks `first..end` of a published xorb as Xet frames, for the
/// signed URL a reconstruction issued.
pub(super) async fn chunks(
    State(hub): State<Hub>,
    Path((id, xorb, first, end)): Path<(Uuid, String, u32, u32)>,
    Query(signed): Query<Signed>,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let key = signing_key(&hub)?;
    // Xet clients request a new reconstruction on 403.
    let denied = || HubError::new(StatusCode::FORBIDDEN, "The chunk URL is invalid or expired");
    let grant = Grant {
        credential: Uuid::try_parse(&signed.credential).map_err(|_| denied())?,
        expires: signed.expires,
    };
    let given = blake3::Hash::from_hex(&signed.signature).map_err(|_| denied())?;
    if first >= end
        || signed.expires <= now()
        || given != chunk_mac(key, id, &xorb, first, end, grant)
    {
        return Err(denied());
    }
    let admission =
        read_admission::acquire_bulk(&hub.server).map_err(|_| HubError::unavailable())?;
    let repository = repository(&hub, id)?;
    grant
        .admit(&hub, &repository, owner.map(|value| value.0), denied)
        .await?;
    let hash = file_hash(&xorb)?;
    let path = repository.layout.xorb_path(&xorb);
    let store = repository.layout.store();
    let metas = hub.cas.chunks(store, &hash, None, &path).await?;
    let selected = metas.get(first as usize..end as usize).ok_or_else(denied)?;
    let length = selected
        .iter()
        .map(|meta| 8 + u64::from(meta.compressed_len))
        .sum::<u64>();
    let stream = futures_util::stream::try_unfold(
        (store.clone(), path, metas, first as usize, end as usize),
        |(store, path, metas, start, end)| async move {
            if start == end {
                return Ok(None);
            }
            // Keep the active range bounded even when the signed URL names a
            // whole xorb. The response owns its bulk admission until EOF/drop.
            const FRAME_BATCH_BYTES: u64 = 8 * 1024 * 1024;
            let head = &metas[start];
            let offset = u64::from(head.offset);
            let next = (start + 1..end)
                .find(|&index| {
                    let chunk = &metas[index];
                    u64::from(chunk.offset) + u64::from(chunk.compressed_len) - offset
                        > FRAME_BATCH_BYTES
                })
                .unwrap_or(end);
            let last = &metas[next - 1];
            let payload = store
                .range_get(
                    &path,
                    offset..u64::from(last.offset) + u64::from(last.compressed_len),
                )
                .await
                .map_err(|error| {
                    HubError::storage(error);
                    std::io::Error::other("reading a Xet frame range failed")
                })?;
            let chunks = Arc::clone(&metas);
            let framed =
                tokio::task::spawn_blocking(move || frames::frames(&chunks[start..next], &payload))
                    .await
                    .map_err(std::io::Error::other)?
                    .map_err(|error| {
                        HubError::corrupt(error);
                        std::io::Error::other("verifying a Xet frame range failed")
                    })?;
            Ok::<_, std::io::Error>(Some((Bytes::from(framed), (store, path, metas, next, end))))
        },
    );
    let response = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response();
    Ok(read_admission::retain(response, admission))
}

impl Cas {
    /// The chunk metadata of a xorb, verified against its name.
    async fn chunks(
        &self,
        store: &Store,
        xorb: &MerkleHash,
        size: Option<u64>,
        path: &ObjectPath,
    ) -> Result<Arc<[ChunkMeta]>, HubError> {
        let key = xorb.hex();
        if let Some(chunks) = self.chunks.get(&key) {
            return Ok(chunks);
        }
        let size = match size {
            Some(size) => size,
            None => store.head(path).await.map_err(HubError::storage)?.size,
        };
        let corrupt = || HubError::internal("A stored xorb is malformed");
        let data_len = usize::try_from(size).map_err(|_| corrupt())?;
        let tail_len = size.min(TAIL_BYTES);
        let tail_start = size - tail_len;
        let tail = store
            .range_get(path, tail_start..size)
            .await
            .map_err(HubError::storage)?;
        let footer = tail
            .len()
            .checked_sub(FOOTER_SIZE)
            .map(|start| tail.slice(start..))
            .ok_or_else(corrupt)?;
        let region = parser::xorb_metadata_region(data_len, &footer).map_err(HubError::corrupt)?;
        let (start, end) = (region.offset as u64, (region.offset + region.len) as u64);
        let metadata = if start >= tail_start {
            tail.slice((start - tail_start) as usize..(end - tail_start) as usize)
        } else {
            store
                .range_get(path, start..end)
                .await
                .map_err(HubError::storage)?
        };
        let (chunks, hash) = parser::xorb_chunks_from_metadata(data_len, &footer, &metadata)
            .map_err(HubError::corrupt)?;
        if hash != *xorb {
            return Err(corrupt());
        }
        let chunks: Arc<[ChunkMeta]> = chunks.into();
        let weight = (chunks.len() * size_of::<ChunkMeta>()) as u64;
        self.chunks.insert(key, Arc::clone(&chunks), weight);
        Ok(chunks)
    }

    /// A shard, verified against its name and catalog size.
    async fn shard(
        &self,
        store: &Store,
        hash: &MerkleHash,
        size: u64,
        path: &ObjectPath,
    ) -> Result<Arc<ShardReader>, HubError> {
        let key = hash.hex();
        if let Some(shard) = self.shards.get(&key) {
            return Ok(shard);
        }
        let (bytes, _) = store
            .get_with_etag_bounded(path, size)
            .await
            .map_err(HubError::storage)?;
        if bytes.len() as u64 != size || compute_data_hash(&bytes) != *hash {
            return Err(HubError::internal("A stored shard failed verification"));
        }
        let shard = Arc::new(ShardReader::from_bytes(bytes, *hash));
        self.shards.insert(key, Arc::clone(&shard), size);
        Ok(shard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(uncompressed_len: u32) -> ChunkMeta {
        ChunkMeta {
            hash: MerkleHash::default(),
            offset: 0,
            compressed_len: uncompressed_len,
            uncompressed_len,
            scheme: crab_xet::xorb::format::CompressionScheme::None,
        }
    }

    fn segment(xorb: MerkleHash, start: u32, end: u32, bytes: u32) -> FileDataSequenceEntry {
        FileDataSequenceEntry::new(xorb, bytes, start, end)
    }

    #[test]
    fn a_range_keeps_only_the_chunks_it_overlaps() {
        let xorb = compute_data_hash(b"xorb");
        let chunks = HashMap::from([(xorb, Arc::from(vec![meta(10), meta(10), meta(10)]))]);
        let segments = [segment(xorb, 0, 3, 30)];
        let (offset, terms) = plan(&segments, &chunks, &(12..18)).unwrap();
        assert_eq!((offset, terms), (2, vec![(xorb, 1, 2, 10)]));
    }

    #[test]
    fn touching_chunk_ranges_merge_into_one_fetch() {
        let xorb = compute_data_hash(b"xorb");
        let merged = merged(&[(xorb, 0, 2, 0), (xorb, 2, 3, 0), (xorb, 5, 6, 0)]);
        assert_eq!(merged[&xorb], vec![(0, 3), (5, 6)]);
    }
}
