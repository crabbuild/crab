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
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use crab_storage::{StorageError, Store};
use crab_xet::{
    hash::{MerkleHash, compute_data_hash},
    shard::ShardReader,
    xorb::{
        format::{ChunkMeta, FOOTER_SIZE},
        parser,
    },
};
use object_store::path::Path as ObjectPath;
use serde_json::json;
use uuid::Uuid;

use super::{Caller, Hub, HubError};
use crate::{
    api::ApiError, auth::Principal, repository::Repository, server::http::owner::Admission,
};

mod reconstruction;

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
        .merge(reconstruction::routes())
        .route(
            "/xet/{repository}/v1/chunks/{prefix}/{hash}",
            get(super::dedup::lookup),
        )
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

pub(super) fn signing_key(hub: &Hub) -> Result<&[u8; 32], HubError> {
    hub.server
        .auth
        .as_ref()
        .and_then(|auth| auth.xet_key())
        .ok_or_else(HubError::unavailable)
}

/// A keyed BLAKE3 MAC over length-prefixed fields.
pub(super) fn mac(key: &[u8; 32], fields: &[&[u8]]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_keyed(key);
    for field in fields {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    hasher.finalize()
}

pub(super) fn dedup_key(
    hub: &Hub,
    repository: Uuid,
    chunk: MerkleHash,
) -> Result<MerkleHash, HubError> {
    let chunk: [u8; 32] = chunk.into();
    Ok(MerkleHash::from(
        *mac(
            signing_key(hub)?,
            &[b"dedup shard", repository.as_bytes(), &chunk],
        )
        .as_bytes(),
    ))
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
    pub(super) fn credential(self) -> Uuid {
        self.credential
    }

    pub(super) async fn principal(
        self,
        hub: &Hub,
        denied: fn() -> HubError,
    ) -> Result<Principal, HubError> {
        if self.credential.is_nil() {
            return Ok(Principal::anonymous());
        }
        let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
        auth.personal_token_grant(self.credential)
            .await
            .map_err(|error| HubError::from_response(&error.into_response()))?
            .ok_or_else(denied)
    }

    async fn admit(
        self,
        hub: &Hub,
        repository: &Repository,
        owner: Option<Arc<Admission>>,
        denied: fn() -> HubError,
    ) -> Result<Principal, HubError> {
        let principal = self.principal(hub, denied).await?;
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
    pub(super) fn content(error: impl Into<crab_read::ReadError>) -> Self {
        Self::from_response(&ApiError::from(error.into()).into_response())
    }

    pub(super) fn storage(error: StorageError) -> Self {
        if matches!(error, StorageError::NotFound { .. }) {
            return Self::entry_not_found();
        }
        tracing::error!(error = %error, "Hugging Face storage request failed");
        Self::internal("A storage request failed")
    }

    pub(super) fn corrupt(error: crab_xet::error::XetError) -> Self {
        tracing::error!(error = %error, "stored Xet content is corrupt");
        Self::internal("Stored content failed verification")
    }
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
