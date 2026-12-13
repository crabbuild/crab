use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::Bytes;
use crab_storage::ETag;
use serde::{Deserialize, Serialize};

use crate::{attributes::PutAttributes, gateway::Repository};

const VERSION: u32 = 2;
const SLOT_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SLOT_RECORD_BYTES: u64 = 4 * 1024;
const MAX_PARTS: usize = 10_000;
const MAX_CAPACITY_SLOTS: usize = 10_000;
const CATALOG_READ_CONCURRENCY: usize = 32;
// One admitted high-fanout part burst should converge in the gateway. Conflicts
// beyond this bound remain retryable across independently scaled instances.
const MAX_STATE_UPDATE_ATTEMPTS: usize = 64;
const MAX_STATE_RETRY_EXPONENT: usize = 5;
// Backend requests use a five-minute timeout. Keep a second timeout window
// before maintenance treats an expired transfer as unable to publish bytes.
const TRANSFER_RECLAIM_GRACE_SECONDS: u64 = 10 * 60;
const COMPLETION_PLAN_CONTEXT: &str = "crab s3 multipart completion plan v1";

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("multipart upload does not exist")]
    NoSuchUpload,
    #[error("multipart upload is no longer open")]
    NotOpen,
    #[error("multipart upload identity does not match the request")]
    Identity,
    #[error("multipart part number is invalid")]
    PartNumber,
    #[error("multipart part is missing or has a different ETag")]
    InvalidPart,
    #[error("multipart parts are not strictly ascending")]
    InvalidPartOrder,
    #[error("a non-final multipart part is smaller than 5 MiB")]
    EntityTooSmall,
    #[error("the completed multipart object exceeds the S3 object limit")]
    EntityTooLarge,
    #[error("multipart staging capacity is exhausted")]
    Capacity,
    #[error("multipart state changed concurrently")]
    Conflict,
    #[error("multipart state update was cancelled")]
    Cancelled,
    #[error("multipart record is corrupt")]
    Decode(#[from] serde_json::Error),
    #[error("multipart storage failed")]
    Storage(#[from] crab_storage::StorageError),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Open,
    Completing,
    Completed,
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Part {
    pub(crate) number: i32,
    pub(crate) etag: String,
    pub(crate) size: u64,
    pub(crate) modified_seconds: u64,
    #[serde(
        default,
        skip_serializing_if = "crate::attributes::Checksums::is_empty"
    )]
    pub(crate) checksums: crate::attributes::Checksums,
    path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Session {
    version: u32,
    pub(crate) id: String,
    pub(crate) bucket: String,
    pub(crate) key: String,
    pub(crate) branch: String,
    pub(crate) path: String,
    pub(crate) principal: String,
    pub(crate) created_seconds: u64,
    expires_seconds: u64,
    max_staged_bytes: u64,
    capacity_slot: u32,
    capacity_generation: u64,
    revision: u64,
    state: State,
    pub(crate) attributes: PutAttributes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checksum_algorithm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checksum_type: Option<String>,
    pub(crate) parts: BTreeMap<i32, Part>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_transfers: BTreeMap<String, TransferReservation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    retired_parts: BTreeMap<String, Part>,
    selected_parts: Option<Vec<(i32, String)>>,
    completion_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) completion_checksums: Option<crate::attributes::Checksums>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListedUpload {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) principal: String,
    pub(crate) created_seconds: u64,
    pub(crate) checksum_algorithm: Option<String>,
    pub(crate) checksum_type: Option<String>,
}

impl From<Session> for ListedUpload {
    fn from(session: Session) -> Self {
        Self {
            id: session.id,
            key: session.key,
            principal: session.principal,
            created_seconds: session.created_seconds,
            checksum_algorithm: session.checksum_algorithm,
            checksum_type: session.checksum_type,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferReservation {
    number: i32,
    size: u64,
    path: String,
}

pub(crate) struct Loaded {
    pub(crate) session: Session,
    etag: ETag,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapacityOwner {
    upload_id: String,
    created_seconds: u64,
    expires_seconds: u64,
}

// Slots are released by CAS to an empty owner, never deleted. The generation
// fences a delayed release after another upload reuses it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapacitySlot {
    version: u32,
    number: u32,
    generation: u64,
    owner: Option<CapacityOwner>,
}

struct LoadedCapacitySlot {
    slot: CapacitySlot,
    etag: ETag,
}

struct CapacityReservation {
    number: u32,
    generation: u64,
}

pub(crate) struct Initiation<'a> {
    pub(crate) bucket: &'a str,
    pub(crate) key: &'a str,
    pub(crate) branch: &'a str,
    pub(crate) path: &'a str,
    pub(crate) principal: &'a str,
    pub(crate) attributes: PutAttributes,
    pub(crate) checksum_algorithm: Option<String>,
    pub(crate) checksum_type: Option<String>,
    pub(crate) now: u64,
}

pub(crate) fn publication_plan_id(upload_id: &str) -> String {
    blake3::Hash::from_bytes(blake3::derive_key(
        COMPLETION_PLAN_CONTEXT,
        upload_id.as_bytes(),
    ))
    .to_hex()
    .to_string()
}

pub(crate) async fn create(repository: &Repository, initiation: Initiation<'_>) -> Result<Session> {
    for _ in 0..8 {
        let id = ulid::Ulid::new().to_string();
        let expires_seconds = initiation
            .now
            .checked_add(repository.config.multipart_upload_ttl_seconds)
            .ok_or(Error::Capacity)?;
        let reservation =
            acquire_capacity(repository, &id, initiation.now, expires_seconds).await?;
        let session = Session {
            version: VERSION,
            id: id.clone(),
            bucket: initiation.bucket.to_owned(),
            key: initiation.key.to_owned(),
            branch: initiation.branch.to_owned(),
            path: initiation.path.to_owned(),
            principal: initiation.principal.to_owned(),
            created_seconds: initiation.now,
            expires_seconds,
            max_staged_bytes: repository.config.multipart_staging_bytes_per_upload,
            capacity_slot: reservation.number,
            capacity_generation: reservation.generation,
            revision: 0,
            state: State::Open,
            attributes: initiation.attributes.clone(),
            checksum_algorithm: initiation.checksum_algorithm.clone(),
            checksum_type: initiation.checksum_type.clone(),
            parts: BTreeMap::new(),
            pending_transfers: BTreeMap::new(),
            retired_parts: BTreeMap::new(),
            selected_parts: None,
            completion_etag: None,
            completion_checksums: None,
        };
        let bytes = serde_json::to_vec(&session)?;
        match repository
            .store
            .create_strict(&state_path(repository, &id), Bytes::from(bytes))
            .await
        {
            Ok(()) => return Ok(session),
            Err(crab_storage::StorageError::StateConflict { .. }) => {
                if load(repository, &id)
                    .await
                    .is_ok_and(|loaded| session_identity_matches(&loaded.session, &session))
                {
                    return Ok(session);
                }
                release_capacity(repository, &id, &reservation).await?;
            }
            Err(error) => {
                let created = load(repository, &id)
                    .await
                    .is_ok_and(|loaded| session_identity_matches(&loaded.session, &session));
                if created {
                    return Ok(session);
                }
                release_capacity(repository, &id, &reservation).await?;
                return Err(error.into());
            }
        }
    }
    Err(Error::Conflict)
}

fn session_identity_matches(actual: &Session, expected: &Session) -> bool {
    actual.version == expected.version
        && actual.id == expected.id
        && actual.bucket == expected.bucket
        && actual.key == expected.key
        && actual.branch == expected.branch
        && actual.path == expected.path
        && actual.principal == expected.principal
        && actual.created_seconds == expected.created_seconds
        && actual.expires_seconds == expected.expires_seconds
        && actual.capacity_slot == expected.capacity_slot
        && actual.capacity_generation == expected.capacity_generation
}

pub(crate) async fn load(repository: &Repository, id: &str) -> Result<Loaded> {
    validate_id(id)?;
    let (bytes, etag) = repository
        .store
        .get_with_etag_bounded(&state_path(repository, id), MAX_RECORD_BYTES)
        .await
        .map_err(|error| match error {
            crab_storage::StorageError::NotFound { .. } => Error::NoSuchUpload,
            error => Error::Storage(error),
        })?;
    let session: Session = serde_json::from_slice(&bytes)?;
    let registered_bytes = registered_bytes(&session).ok();
    let transient_bytes = transient_bytes(&session).ok();
    let registered_paths = session
        .parts
        .values()
        .map(|part| part.path.as_str())
        .collect::<BTreeSet<_>>();
    let pending_paths = session
        .pending_transfers
        .values()
        .map(|transfer| transfer.path.as_str())
        .collect::<BTreeSet<_>>();
    let retired_paths = session
        .retired_parts
        .values()
        .map(|part| part.path.as_str())
        .collect::<BTreeSet<_>>();
    if session.version != VERSION
        || session.id != id
        || session.parts.len() > MAX_PARTS
        || session
            .pending_transfers
            .len()
            .checked_add(session.retired_parts.len())
            .is_none_or(|count| count > MAX_PARTS)
        || session.parts.iter().any(|(number, part)| {
            number != &part.number
                || !(1..=10_000).contains(number)
                || !valid_part_path(id, *number, &part.path)
        })
        || registered_paths.len() != session.parts.len()
        || session
            .pending_transfers
            .iter()
            .any(|(transfer_id, transfer)| {
                validate_id(transfer_id).is_err()
                    || !(1..=10_000).contains(&transfer.number)
                    || transfer.path != transfer_path(id, transfer.number, transfer_id)
            })
        || session.retired_parts.iter().any(|(path, part)| {
            path != &part.path
                || !(1..=10_000).contains(&part.number)
                || !valid_part_path(id, part.number, &part.path)
        })
        || !registered_paths.is_disjoint(&pending_paths)
        || !registered_paths.is_disjoint(&retired_paths)
        || !pending_paths.is_disjoint(&retired_paths)
        || registered_bytes.is_none_or(|bytes| bytes > session.max_staged_bytes)
        || transient_bytes.is_none_or(|bytes| bytes > session.max_staged_bytes)
    {
        return Err(Error::Identity);
    }
    Ok(Loaded { session, etag })
}

pub(crate) async fn load_open(repository: &Repository, id: &str, now: u64) -> Result<Loaded> {
    let loaded = load(repository, id).await?;
    if matches!(loaded.session.state, State::Open) && now >= loaded.session.expires_seconds {
        abort(repository, loaded).await?;
        return Err(Error::NotOpen);
    }
    if matches!(loaded.session.state, State::Open) {
        Ok(loaded)
    } else {
        Err(Error::NotOpen)
    }
}

pub(crate) async fn load_completion(repository: &Repository, id: &str, now: u64) -> Result<Loaded> {
    let loaded = load(repository, id).await?;
    if matches!(loaded.session.state, State::Open) && now >= loaded.session.expires_seconds {
        abort(repository, loaded).await?;
        return Err(Error::NotOpen);
    }
    if matches!(loaded.session.state, State::Aborted) {
        Err(Error::NotOpen)
    } else {
        Ok(loaded)
    }
}

async fn acquire_capacity(
    repository: &Repository,
    upload_id: &str,
    created_seconds: u64,
    expires_seconds: u64,
) -> Result<CapacityReservation> {
    let count = repository.config.max_active_multipart_uploads;
    let start = upload_id.bytes().fold(0_usize, |value, byte| {
        value.rotate_left(5) ^ usize::from(byte)
    }) % count;
    for offset in 0..count {
        let number = u32::try_from((start + offset) % count).map_err(|_| Error::Capacity)?;
        let path = capacity_path(repository, number);
        let owner = CapacityOwner {
            upload_id: upload_id.to_owned(),
            created_seconds,
            expires_seconds,
        };
        let initial = CapacitySlot {
            version: SLOT_VERSION,
            number,
            generation: 0,
            owner: Some(owner.clone()),
        };
        let initial_bytes = Bytes::from(serde_json::to_vec(&initial)?);
        match repository.store.create_strict(&path, initial_bytes).await {
            Ok(()) => {
                return Ok(CapacityReservation {
                    number,
                    generation: 0,
                });
            }
            Err(crab_storage::StorageError::StateConflict { .. }) => {}
            Err(error) => {
                let loaded = load_capacity_path(repository, &path).await;
                if loaded
                    .as_ref()
                    .is_ok_and(|loaded| loaded.slot.owner.as_ref() == Some(&owner))
                {
                    return Ok(CapacityReservation {
                        number,
                        generation: 0,
                    });
                }
                return Err(error.into());
            }
        }
        let loaded = load_capacity_path(repository, &path).await?;
        if loaded.slot.generation == 0 && loaded.slot.owner.as_ref() == Some(&owner) {
            return Ok(CapacityReservation {
                number,
                generation: 0,
            });
        }
        if loaded.slot.owner.is_some() {
            continue;
        }
        let generation = loaded.slot.generation.saturating_add(1);
        let replacement = CapacitySlot {
            owner: Some(owner.clone()),
            generation,
            ..loaded.slot
        };
        let bytes = Bytes::from(serde_json::to_vec(&replacement)?);
        match repository.store.update(&path, bytes, loaded.etag).await {
            Ok(_) => return Ok(CapacityReservation { number, generation }),
            Err(crab_storage::StorageError::StateConflict { .. }) => continue,
            Err(error) => {
                let current = load_capacity_path(repository, &path).await;
                if current.as_ref().is_ok_and(|current| {
                    current.slot.generation == generation
                        && current.slot.owner.as_ref() == Some(&owner)
                }) {
                    return Ok(CapacityReservation { number, generation });
                }
                return Err(error.into());
            }
        }
    }
    Err(Error::Capacity)
}

async fn load_capacity_path(
    repository: &Repository,
    path: &object_store::path::Path,
) -> Result<LoadedCapacitySlot> {
    let (bytes, etag) = repository
        .store
        .get_with_etag_bounded(path, MAX_SLOT_RECORD_BYTES)
        .await?;
    let slot: CapacitySlot = serde_json::from_slice(&bytes)?;
    if slot.version != SLOT_VERSION || capacity_path(repository, slot.number) != *path {
        return Err(Error::Identity);
    }
    Ok(LoadedCapacitySlot { slot, etag })
}

async fn release_capacity(
    repository: &Repository,
    upload_id: &str,
    reservation: &CapacityReservation,
) -> Result<()> {
    let path = capacity_path(repository, reservation.number);
    for _ in 0..MAX_STATE_UPDATE_ATTEMPTS {
        let loaded = load_capacity_path(repository, &path).await?;
        let owned = loaded.slot.generation == reservation.generation
            && loaded
                .slot
                .owner
                .as_ref()
                .is_some_and(|owner| owner.upload_id == upload_id);
        if !owned {
            return Ok(());
        }
        let released = CapacitySlot {
            owner: None,
            ..loaded.slot
        };
        let bytes = Bytes::from(serde_json::to_vec(&released)?);
        match repository.store.update(&path, bytes, loaded.etag).await {
            Ok(_) => return Ok(()),
            Err(crab_storage::StorageError::StateConflict { .. }) => continue,
            Err(error) => {
                let current = load_capacity_path(repository, &path).await;
                if current.as_ref().is_ok_and(|current| {
                    current.slot.generation != reservation.generation
                        || current
                            .slot
                            .owner
                            .as_ref()
                            .is_none_or(|owner| owner.upload_id != upload_id)
                }) {
                    return Ok(());
                }
                return Err(error.into());
            }
        }
    }
    Err(Error::Conflict)
}

pub(crate) fn authorize(session: &Session, bucket: &str, key: &str, principal: &str) -> Result<()> {
    if session.bucket != bucket || session.key != key || session.principal != principal {
        return Err(Error::Identity);
    }
    Ok(())
}

fn capacity_path(repository: &Repository, number: u32) -> object_store::path::Path {
    repository
        .layout
        .repo_path(&format!("s3/multipart/capacity/{number:05}.json"))
}

pub(crate) async fn register_part(
    repository: &Repository,
    loaded: Loaded,
    number: i32,
    spool: &crate::content::Spool,
    etag: String,
    checksums: crate::attributes::Checksums,
    now: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Part> {
    if !(1..=10_000).contains(&number) {
        return Err(Error::PartNumber);
    }
    let transfer_id = reserve_transfer(repository, loaded, number, spool.size, now, cancel).await?;
    // The durable transfer identity owns this path before bytes move. A losing
    // registration can therefore delete its payload without touching a winner.
    let part = Part {
        number,
        etag,
        size: spool.size,
        modified_seconds: now,
        checksums,
        path: transfer_id.reservation.path.clone(),
    };
    if let Err(error) = upload_reserved_part(repository, &transfer_id, spool, now, cancel).await {
        cleanup_failed_transfer(repository, &transfer_id, &part).await;
        return Err(error.into());
    }
    let mut loaded = match load(repository, &transfer_id.upload_id).await {
        Ok(loaded) => loaded,
        Err(error) => {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(error);
        }
    };
    for attempt in 0..MAX_STATE_UPDATE_ATTEMPTS {
        if loaded
            .session
            .parts
            .get(&number)
            .is_some_and(|registered| registered.path == part.path)
            && !loaded
                .session
                .pending_transfers
                .contains_key(&transfer_id.id)
        {
            return Ok(part);
        }
        if !matches!(loaded.session.state, State::Open) {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::NotOpen);
        }
        if loaded.session.pending_transfers.get(&transfer_id.id) != Some(&transfer_id.reservation) {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::Conflict);
        }
        let replaced = loaded.session.parts.insert(number, part.clone());
        loaded.session.pending_transfers.remove(&transfer_id.id);
        if let Some(replaced) = replaced.as_ref()
            && replaced.path != part.path
        {
            loaded
                .session
                .retired_parts
                .insert(replaced.path.clone(), replaced.clone());
        }
        if loaded.session.parts.len() > MAX_PARTS {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::PartNumber);
        }
        let staged_bytes = match registered_bytes(&loaded.session) {
            Ok(bytes) => bytes,
            Err(error) => {
                cleanup_failed_transfer(repository, &transfer_id, &part).await;
                return Err(error);
            }
        };
        if staged_bytes > loaded.session.max_staged_bytes {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::Capacity);
        }
        let transient_bytes = match transient_bytes(&loaded.session) {
            Ok(bytes) => bytes,
            Err(error) => {
                cleanup_failed_transfer(repository, &transfer_id, &part).await;
                return Err(error);
            }
        };
        if transient_bytes > loaded.session.max_staged_bytes {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::Capacity);
        }
        if cancel.is_cancelled() {
            cleanup_failed_transfer(repository, &transfer_id, &part).await;
            return Err(Error::Cancelled);
        }
        loaded.session.revision = loaded.session.revision.saturating_add(1);
        match save(repository, &loaded).await {
            Ok(()) => {
                if let Some(replaced) = replaced {
                    cleanup_retired_part(repository, &loaded.session.id, &replaced).await;
                }
                return Ok(part);
            }
            Err(Error::Conflict) => {
                if attempt + 1 == MAX_STATE_UPDATE_ATTEMPTS {
                    break;
                }
                if let Err(error) =
                    wait_for_state_retry(&loaded.session.id, number, attempt, cancel).await
                {
                    cleanup_failed_transfer(repository, &transfer_id, &part).await;
                    return Err(error);
                }
                loaded = match load(repository, &loaded.session.id).await {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        cleanup_failed_transfer(repository, &transfer_id, &part).await;
                        return Err(error);
                    }
                };
            }
            Err(error) => {
                let Ok(current) = load(repository, &loaded.session.id).await else {
                    // The update outcome is ambiguous while its state cannot be
                    // read back. Retain the unique payload for later recovery.
                    return Err(error);
                };
                if current
                    .session
                    .parts
                    .get(&number)
                    .is_some_and(|registered| registered.path == part.path)
                {
                    if let Some(replaced) = replaced {
                        cleanup_retired_part(repository, &current.session.id, &replaced).await;
                    }
                    return Ok(part);
                }
                cleanup_unreferenced_part(repository, &current.session, &part).await;
                release_transfer_reservation(repository, &transfer_id).await;
                return Err(error);
            }
        }
    }
    cleanup_failed_transfer(repository, &transfer_id, &part).await;
    Err(Error::Conflict)
}

struct TransferId {
    upload_id: String,
    id: String,
    expires_seconds: u64,
    reservation: TransferReservation,
}

async fn reserve_transfer(
    repository: &Repository,
    mut loaded: Loaded,
    number: i32,
    size: u64,
    now: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<TransferId> {
    let id = ulid::Ulid::new().to_string();
    let transfer = TransferId {
        upload_id: loaded.session.id.clone(),
        expires_seconds: loaded.session.expires_seconds,
        reservation: TransferReservation {
            number,
            size,
            path: transfer_path(&loaded.session.id, number, &id),
        },
        id,
    };
    for attempt in 0..MAX_STATE_UPDATE_ATTEMPTS {
        if !matches!(loaded.session.state, State::Open) {
            return Err(Error::NotOpen);
        }
        if now >= loaded.session.expires_seconds {
            abort(repository, loaded).await?;
            return Err(Error::NotOpen);
        }
        if loaded
            .session
            .pending_transfers
            .len()
            .checked_add(loaded.session.retired_parts.len())
            .is_none_or(|count| count >= MAX_PARTS)
        {
            return Err(Error::Capacity);
        }
        let registered = registered_bytes(&loaded.session)?;
        let replaced = loaded
            .session
            .parts
            .get(&number)
            .map_or(0, |part| part.size);
        let projected = registered
            .checked_sub(replaced)
            .and_then(|bytes| bytes.checked_add(size))
            .ok_or(Error::Capacity)?;
        let transient = transient_bytes(&loaded.session)?
            .checked_add(size)
            .ok_or(Error::Capacity)?;
        if projected > loaded.session.max_staged_bytes
            || transient > loaded.session.max_staged_bytes
        {
            return Err(Error::Capacity);
        }
        loaded
            .session
            .pending_transfers
            .insert(transfer.id.clone(), transfer.reservation.clone());
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        loaded.session.revision = loaded.session.revision.saturating_add(1);
        match save(repository, &loaded).await {
            Ok(()) => return Ok(transfer),
            Err(Error::Conflict) if attempt + 1 < MAX_STATE_UPDATE_ATTEMPTS => {
                wait_for_state_retry(&loaded.session.id, number, attempt, cancel).await?;
                loaded = load(repository, &loaded.session.id).await?;
            }
            Err(Error::Conflict) => return Err(Error::Conflict),
            Err(error) => {
                let current = load(repository, &loaded.session.id).await;
                if let Ok(current) = current
                    && current.session.pending_transfers.get(&transfer.id)
                        == Some(&transfer.reservation)
                {
                    if matches!(current.session.state, State::Open) {
                        return Ok(transfer);
                    }
                    release_transfer_reservation(repository, &transfer).await;
                    return Err(Error::NotOpen);
                }
                return Err(error);
            }
        }
    }
    Err(Error::Conflict)
}

async fn upload_reserved_part(
    repository: &Repository,
    transfer: &TransferId,
    spool: &crate::content::Spool,
    now: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> std::result::Result<(), crab_storage::StorageError> {
    let transfer_cancel = cancel.child_token();
    let deadline = tokio::time::sleep(Duration::from_secs(
        transfer.expires_seconds.saturating_sub(now),
    ));
    let path = repository.layout.repo_path(&transfer.reservation.path);
    let upload = repository.store.put_multipart_file_retry(
        &path,
        spool.path(),
        spool.size,
        spool.digests.blake3,
        8 * 1024 * 1024,
        &transfer_cancel,
        None,
    );
    tokio::pin!(deadline);
    tokio::pin!(upload);
    tokio::select! {
        biased;
        result = &mut upload => result,
        () = &mut deadline => {
            // Drain provider abort before returning so the grace window starts
            // after this process can no longer publish the reserved payload.
            transfer_cancel.cancel();
            upload.await
        }
    }
}

fn transfer_path(upload_id: &str, number: i32, transfer_id: &str) -> String {
    format!("s3/multipart/parts/{upload_id}/{number}/{transfer_id}")
}

fn valid_part_path(upload_id: &str, number: i32, path: &str) -> bool {
    let prefix = format!("s3/multipart/parts/{upload_id}/{number}/");
    path.strip_prefix(&prefix)
        .is_some_and(|transfer_id| validate_id(transfer_id).is_ok())
}

fn registered_bytes(session: &Session) -> Result<u64> {
    session
        .parts
        .values()
        .try_fold(0_u64, |total, part| total.checked_add(part.size))
        .ok_or(Error::Capacity)
}

fn pending_bytes(session: &Session) -> Result<u64> {
    session
        .pending_transfers
        .values()
        .try_fold(0_u64, |total, transfer| total.checked_add(transfer.size))
        .ok_or(Error::Capacity)
}

fn retired_bytes(session: &Session) -> Result<u64> {
    session
        .retired_parts
        .values()
        .try_fold(0_u64, |total, part| total.checked_add(part.size))
        .ok_or(Error::Capacity)
}

fn transient_bytes(session: &Session) -> Result<u64> {
    pending_bytes(session)?
        .checked_add(retired_bytes(session)?)
        .ok_or(Error::Capacity)
}

async fn cleanup_failed_transfer(repository: &Repository, transfer: &TransferId, part: &Part) {
    if cleanup_part_object(repository, &transfer.upload_id, part).await {
        release_transfer_reservation(repository, transfer).await;
    }
}

async fn release_transfer_reservation(repository: &Repository, transfer: &TransferId) {
    for _ in 0..MAX_STATE_UPDATE_ATTEMPTS {
        let mut loaded = match load(repository, &transfer.upload_id).await {
            Ok(loaded) => loaded,
            Err(Error::NoSuchUpload | Error::NotOpen) => return,
            Err(error) => {
                tracing::warn!(upload_id = %transfer.upload_id, %error, "multipart transfer reservation cleanup failed");
                return;
            }
        };
        if loaded.session.pending_transfers.get(&transfer.id) != Some(&transfer.reservation) {
            return;
        }
        loaded.session.pending_transfers.remove(&transfer.id);
        loaded.session.revision = loaded.session.revision.saturating_add(1);
        match save(repository, &loaded).await {
            Ok(()) => {
                if matches!(loaded.session.state, State::Completed | State::Aborted)
                    && let Err(error) = cleanup_terminal(repository, &loaded.session).await
                {
                    tracing::warn!(upload_id = %transfer.upload_id, %error, "terminal multipart cleanup failed after transfer release");
                }
                return;
            }
            Err(Error::Conflict) => tokio::task::yield_now().await,
            Err(error) => {
                tracing::warn!(upload_id = %transfer.upload_id, %error, "multipart transfer reservation cleanup failed");
                return;
            }
        }
    }
    tracing::warn!(upload_id = %transfer.upload_id, "multipart transfer reservation cleanup conflicted");
}

async fn cleanup_retired_part(repository: &Repository, upload_id: &str, part: &Part) {
    if !cleanup_part_object(repository, upload_id, part).await {
        return;
    }
    for _ in 0..MAX_STATE_UPDATE_ATTEMPTS {
        let mut loaded = match load(repository, upload_id).await {
            Ok(loaded) => loaded,
            Err(Error::NoSuchUpload) => return,
            Err(error) => {
                tracing::warn!(%upload_id, %error, "multipart retired-part record cleanup failed");
                return;
            }
        };
        if loaded.session.retired_parts.get(&part.path) != Some(part) {
            return;
        }
        loaded.session.retired_parts.remove(&part.path);
        loaded.session.revision = loaded.session.revision.saturating_add(1);
        match save(repository, &loaded).await {
            Ok(()) => return,
            Err(Error::Conflict) => tokio::task::yield_now().await,
            Err(error) => {
                tracing::warn!(%upload_id, %error, "multipart retired-part record cleanup failed");
                return;
            }
        }
    }
    tracing::warn!(%upload_id, "multipart retired-part record cleanup conflicted");
}

async fn cleanup_unreferenced_part(repository: &Repository, session: &Session, part: &Part) {
    if session
        .parts
        .values()
        .any(|registered| registered.path == part.path)
    {
        return;
    }
    cleanup_part_object(repository, &session.id, part).await;
}

async fn cleanup_part_object(repository: &Repository, upload_id: &str, part: &Part) -> bool {
    cleanup_transfer_object(repository, upload_id, part.number, &part.path).await
}

async fn cleanup_transfer_object(
    repository: &Repository,
    upload_id: &str,
    part_number: i32,
    path: &str,
) -> bool {
    let path = repository.layout.repo_path(path);
    match repository.store.delete(&path).await {
        Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => true,
        Err(error) => {
            tracing::warn!(
                %upload_id,
                part_number,
                %error,
                "multipart orphan cleanup failed"
            );
            false
        }
    }
}

async fn wait_for_state_retry(
    upload_id: &str,
    part_number: i32,
    attempt: usize,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    let base_ms = 1_u64 << attempt.min(MAX_STATE_RETRY_EXPONENT);
    let seed = upload_id.bytes().fold(part_number as u64, |value, byte| {
        value.rotate_left(5) ^ u64::from(byte)
    });
    let jitter_ms = seed.wrapping_add(attempt as u64) % (base_ms + 1);
    tokio::select! {
        () = cancel.cancelled() => Err(Error::Cancelled),
        () = tokio::time::sleep(Duration::from_millis(base_ms + jitter_ms)) => Ok(()),
    }
}

pub(crate) async fn part_stream(
    repository: &Repository,
    part: &Part,
) -> Result<
    impl futures_util::Stream<Item = std::result::Result<Bytes, crab_storage::StorageError>>
    + Send
    + 'static,
> {
    let (metadata, range, stream) = repository
        .store
        .get_stream(&repository.layout.repo_path(&part.path), None)
        .await?;
    if metadata.size != part.size || range != (0..part.size) {
        return Err(Error::InvalidPart);
    }
    Ok(stream)
}

pub(crate) fn parts_stream<'a>(
    repository: &'a Repository,
    parts: &'a [Part],
) -> impl futures_util::Stream<Item = Result<Bytes>> + Send + 'a {
    use futures_util::{StreamExt as _, TryStreamExt as _};

    futures_util::stream::iter(parts)
        .then(move |part| part_stream(repository, part))
        .map_ok(|stream| stream.map_err(Error::Storage))
        .try_flatten()
}

pub(crate) async fn freeze(
    repository: &Repository,
    mut loaded: Loaded,
    selected: &[(i32, String)],
    max_total_bytes: u64,
) -> Result<(Session, Vec<Part>)> {
    if matches!(loaded.session.state, State::Completing) {
        if loaded.session.selected_parts.as_deref() != Some(selected) {
            return Err(Error::InvalidPart);
        }
        let parts = selected
            .iter()
            .map(|(number, _)| {
                loaded
                    .session
                    .parts
                    .get(number)
                    .cloned()
                    .ok_or(Error::InvalidPart)
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok((loaded.session, parts));
    }
    if !matches!(loaded.session.state, State::Open) {
        return Err(Error::NotOpen);
    }
    if selected.is_empty() || selected.len() > MAX_PARTS {
        return Err(Error::InvalidPart);
    }
    let mut previous = 0;
    let mut total_bytes = 0_u64;
    let mut parts = Vec::with_capacity(selected.len());
    for (index, (number, etag)) in selected.iter().enumerate() {
        if *number <= previous {
            return Err(Error::InvalidPartOrder);
        }
        previous = *number;
        let part = loaded.session.parts.get(number).ok_or(Error::InvalidPart)?;
        if &part.etag != etag {
            return Err(Error::InvalidPart);
        }
        if index + 1 != selected.len() && part.size < 5 * 1024 * 1024 {
            return Err(Error::EntityTooSmall);
        }
        total_bytes = total_bytes
            .checked_add(part.size)
            .ok_or(Error::EntityTooLarge)?;
        if total_bytes > max_total_bytes {
            return Err(Error::EntityTooLarge);
        }
        parts.push(part.clone());
    }
    loaded.session.state = State::Completing;
    // The state transition fences every transfer that has not registered yet.
    // Retaining its reservation keeps late or crashed payloads quota-accounted.
    loaded.session.selected_parts = Some(selected.to_vec());
    loaded.session.revision = loaded.session.revision.saturating_add(1);
    save(repository, &loaded).await?;
    Ok((loaded.session, parts))
}

#[cfg(test)]
pub(crate) async fn part_bytes(repository: &Repository, part: &Part) -> Result<Bytes> {
    let (bytes, _) = repository
        .store
        .get_with_etag_bounded(&repository.layout.repo_path(&part.path), part.size)
        .await?;
    if bytes.len() as u64 != part.size || crate::gateway::md5_hex(&bytes) != part.etag {
        return Err(Error::InvalidPart);
    }
    Ok(bytes)
}

pub(crate) async fn complete(
    repository: &Repository,
    mut loaded: Loaded,
    etag: String,
    checksums: crate::attributes::Checksums,
) -> Result<()> {
    if matches!(loaded.session.state, State::Completed) {
        return if loaded.session.completion_etag.as_deref() == Some(&etag)
            && loaded.session.completion_checksums.as_ref() == Some(&checksums)
        {
            Ok(())
        } else {
            Err(Error::InvalidPart)
        };
    }
    if !matches!(loaded.session.state, State::Completing) {
        return Err(Error::NotOpen);
    }
    if let Some((planned_etag, planned_checksums)) = planned_completion(&loaded.session)?
        && (planned_etag != etag || planned_checksums != checksums)
    {
        return Err(Error::InvalidPart);
    }
    loaded.session.state = State::Completed;
    loaded.session.completion_etag = Some(etag);
    loaded.session.completion_checksums = Some(checksums);
    loaded.session.revision = loaded.session.revision.saturating_add(1);
    save(repository, &loaded).await?;
    if let Err(error) = cleanup_terminal(repository, &loaded.session).await {
        tracing::warn!(upload_id = %loaded.session.id, %error, "completed multipart cleanup failed");
    }
    Ok(())
}

pub(crate) async fn record_completion_outcome(
    repository: &Repository,
    id: &str,
    etag: &str,
    checksums: &crate::attributes::Checksums,
) -> Result<Session> {
    for _ in 0..MAX_STATE_UPDATE_ATTEMPTS {
        let mut loaded = load(repository, id).await?;
        if !matches!(loaded.session.state, State::Completing | State::Completed) {
            return Err(Error::NotOpen);
        }
        match planned_completion(&loaded.session)? {
            Some((recorded_etag, recorded_checksums))
                if recorded_etag == etag && &recorded_checksums == checksums =>
            {
                return Ok(loaded.session);
            }
            Some(_) => return Err(Error::InvalidPart),
            None if matches!(loaded.session.state, State::Completed) => {
                return Err(Error::InvalidPart);
            }
            None => {}
        }
        loaded.session.completion_etag = Some(etag.to_owned());
        loaded.session.completion_checksums = Some(checksums.clone());
        loaded.session.revision = loaded.session.revision.saturating_add(1);
        match save(repository, &loaded).await {
            Ok(()) => return Ok(loaded.session),
            Err(Error::Conflict) => tokio::task::yield_now().await,
            Err(error) => return Err(error),
        }
    }
    Err(Error::Conflict)
}

pub(crate) fn planned_completion(
    session: &Session,
) -> Result<Option<(String, crate::attributes::Checksums)>> {
    match (
        session.completion_etag.as_ref(),
        session.completion_checksums.as_ref(),
    ) {
        (Some(etag), Some(checksums)) => Ok(Some((etag.clone(), checksums.clone()))),
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(Error::InvalidPart),
    }
}

pub(crate) fn completed_etag<'a>(
    session: &'a Session,
    selected: &[(i32, String)],
) -> Result<Option<&'a str>> {
    if !matches!(session.state, State::Completed) {
        return Ok(None);
    }
    if session.selected_parts.as_deref() != Some(selected) {
        return Err(Error::InvalidPart);
    }
    Ok(session.completion_etag.as_deref())
}

pub(crate) fn is_completing(session: &Session) -> bool {
    matches!(session.state, State::Completing)
}

pub(crate) fn frozen_parts(session: &Session) -> Result<Option<Vec<Part>>> {
    if !matches!(session.state, State::Completing) {
        return Ok(None);
    }
    let selected = session.selected_parts.as_ref().ok_or(Error::InvalidPart)?;
    selected
        .iter()
        .map(|(number, etag)| {
            session
                .parts
                .get(number)
                .filter(|part| &part.etag == etag)
                .cloned()
                .ok_or(Error::InvalidPart)
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

pub(crate) async fn abort(repository: &Repository, mut loaded: Loaded) -> Result<()> {
    if !matches!(loaded.session.state, State::Open) {
        return Err(Error::NotOpen);
    }
    loaded.session.state = State::Aborted;
    loaded.session.revision = loaded.session.revision.saturating_add(1);
    save(repository, &loaded).await?;
    if let Err(error) = cleanup_terminal(repository, &loaded.session).await {
        // The durable terminal state prevents future registration. Retaining
        // capacity lets restart maintenance retry physical cleanup safely.
        tracing::warn!(upload_id = %loaded.session.id, %error, "aborted multipart cleanup failed");
    }
    Ok(())
}

async fn cleanup_terminal(repository: &Repository, session: &Session) -> Result<bool> {
    // A live transfer can publish after the first prefix deletion. Keep the
    // durable slot until every transfer has either cleaned itself or expired.
    if !session.pending_transfers.is_empty() {
        return Ok(false);
    }
    cleanup_parts(repository, &session.id).await?;
    release_capacity(
        repository,
        &session.id,
        &CapacityReservation {
            number: session.capacity_slot,
            generation: session.capacity_generation,
        },
    )
    .await?;
    Ok(true)
}

async fn cleanup_parts(repository: &Repository, id: &str) -> Result<()> {
    let prefix = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{id}/"));
    repository.store.delete_prefix(&prefix).await?;
    Ok(())
}

async fn reap_retired_parts(repository: &Repository, mut loaded: Loaded) -> Result<Loaded> {
    use futures_util::StreamExt as _;

    if loaded.session.retired_parts.is_empty() {
        return Ok(loaded);
    }
    let retired = loaded
        .session
        .retired_parts
        .values()
        .cloned()
        .collect::<Vec<_>>();
    let upload_id = loaded.session.id.clone();
    let removed = futures_util::stream::iter(retired)
        .map(|part| {
            let upload_id = &upload_id;
            async move {
                cleanup_part_object(repository, upload_id, &part)
                    .await
                    .then_some(part)
            }
        })
        .buffer_unordered(CATALOG_READ_CONCURRENCY)
        .filter_map(std::future::ready)
        .collect::<Vec<_>>()
        .await;
    if removed.is_empty() {
        return Ok(loaded);
    }
    for part in removed {
        if loaded.session.retired_parts.get(&part.path) == Some(&part) {
            loaded.session.retired_parts.remove(&part.path);
        }
    }
    loaded.session.revision = loaded.session.revision.saturating_add(1);
    save(repository, &loaded).await?;
    load(repository, &loaded.session.id).await
}

async fn reap_expired_transfers(
    repository: &Repository,
    mut loaded: Loaded,
    now: u64,
) -> Result<Loaded> {
    use futures_util::StreamExt as _;

    let reclaim_after = loaded
        .session
        .expires_seconds
        .saturating_add(TRANSFER_RECLAIM_GRACE_SECONDS);
    if now < reclaim_after || loaded.session.pending_transfers.is_empty() {
        return Ok(loaded);
    }
    let transfers = loaded
        .session
        .pending_transfers
        .iter()
        .map(|(id, transfer)| (id.clone(), transfer.clone()))
        .collect::<Vec<_>>();
    let upload_id = loaded.session.id.clone();
    let removed = futures_util::stream::iter(transfers)
        .map(|(id, transfer)| {
            let upload_id = &upload_id;
            async move {
                cleanup_transfer_object(repository, upload_id, transfer.number, &transfer.path)
                    .await
                    .then_some((id, transfer))
            }
        })
        .buffer_unordered(CATALOG_READ_CONCURRENCY)
        .filter_map(std::future::ready)
        .collect::<Vec<_>>()
        .await;
    if removed.is_empty() {
        return Ok(loaded);
    }
    for (id, transfer) in removed {
        if loaded.session.pending_transfers.get(&id) == Some(&transfer) {
            loaded.session.pending_transfers.remove(&id);
        }
    }
    loaded.session.revision = loaded.session.revision.saturating_add(1);
    save(repository, &loaded).await?;
    load(repository, &loaded.session.id).await
}

pub(crate) async fn list(repository: &Repository, now: u64) -> Result<Vec<ListedUpload>> {
    use futures_util::StreamExt as _;

    let prefix = repository.layout.repo_path("s3/multipart/capacity/");
    let slots = repository
        .store
        .list_prefix_bounded(&prefix, MAX_CAPACITY_SLOTS)
        .await?
        .ok_or(Error::Capacity)?;
    let results = futures_util::stream::iter(slots)
        .map(|object| list_session_for_slot(repository, object.location, now))
        .buffer_unordered(CATALOG_READ_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    let mut sessions = Vec::new();
    for result in results {
        if let Some(session) = result? {
            sessions.push(session);
        }
    }
    sessions.sort_by(|left, right| (&left.key, &left.id).cmp(&(&right.key, &right.id)));
    Ok(sessions)
}

async fn list_session_for_slot(
    repository: &Repository,
    path: object_store::path::Path,
    now: u64,
) -> Result<Option<ListedUpload>> {
    let slot = load_capacity_path(repository, &path).await?.slot;
    let Some(owner) = slot.owner else {
        return Ok(None);
    };
    let loaded = match load(repository, &owner.upload_id).await {
        Ok(loaded) => loaded,
        Err(Error::NoSuchUpload) => return Ok(None),
        Err(error) => return Err(error),
    };
    if loaded.session.capacity_slot != slot.number
        || loaded.session.capacity_generation != slot.generation
        || loaded.session.expires_seconds != owner.expires_seconds
    {
        return Err(Error::Identity);
    }
    if !matches!(loaded.session.state, State::Open) {
        return Ok(None);
    }
    if now >= loaded.session.expires_seconds {
        return match abort(repository, loaded).await {
            Ok(()) | Err(Error::Conflict) | Err(Error::NotOpen) => Ok(None),
            Err(error) => Err(error),
        };
    }
    Ok(Some(loaded.session.into()))
}

#[derive(Default)]
pub(crate) struct SweepStats {
    pub(crate) expired: usize,
    pub(crate) terminal_cleanups: usize,
    pub(crate) missing_cleanups: usize,
    pub(crate) published_recoveries: usize,
    pub(crate) reconciliation_failures: usize,
    pub(crate) publication_recovery_failures: usize,
    pub(crate) unresolved_completions: usize,
    completing: Vec<Loaded>,
}

impl SweepStats {
    pub(crate) fn take_completing(&mut self) -> Vec<Loaded> {
        std::mem::take(&mut self.completing)
    }

    fn failed() -> Self {
        Self {
            reconciliation_failures: 1,
            ..Self::default()
        }
    }

    fn record_failure(&mut self) {
        self.reconciliation_failures = self.reconciliation_failures.saturating_add(1);
    }
}

pub(crate) async fn sweep(repository: &Repository, now: u64) -> Result<SweepStats> {
    use futures_util::StreamExt as _;

    let prefix = repository.layout.repo_path("s3/multipart/capacity/");
    let slots = repository
        .store
        .list_prefix_bounded(&prefix, MAX_CAPACITY_SLOTS)
        .await?
        .ok_or(Error::Capacity)?;
    let mut reconciled = futures_util::stream::iter(slots)
        .map(|object| reconcile_capacity_slot(repository, object.location, now))
        .buffer_unordered(CATALOG_READ_CONCURRENCY);
    let mut stats = SweepStats::default();
    while let Some(mut item) = reconciled.next().await {
        stats.expired += item.expired;
        stats.terminal_cleanups += item.terminal_cleanups;
        stats.missing_cleanups += item.missing_cleanups;
        stats.reconciliation_failures += item.reconciliation_failures;
        stats.completing.append(&mut item.completing);
    }
    Ok(stats)
}

async fn reconcile_capacity_slot(
    repository: &Repository,
    path: object_store::path::Path,
    now: u64,
) -> SweepStats {
    let loaded_slot = match load_capacity_path(repository, &path).await {
        Ok(slot) => slot,
        Err(error) => {
            tracing::warn!(%path, %error, "multipart capacity record reconciliation failed");
            return SweepStats::failed();
        }
    };
    let Some(owner) = loaded_slot.slot.owner.clone() else {
        return SweepStats::default();
    };
    let reservation = CapacityReservation {
        number: loaded_slot.slot.number,
        generation: loaded_slot.slot.generation,
    };
    match load(repository, &owner.upload_id).await {
        Ok(mut loaded) => {
            if loaded.session.capacity_slot != reservation.number
                || loaded.session.capacity_generation != reservation.generation
                || loaded.session.expires_seconds != owner.expires_seconds
            {
                tracing::warn!(upload_id = %owner.upload_id, "multipart capacity ownership mismatch");
                return SweepStats::failed();
            }
            let mut stats = SweepStats::default();
            loaded = match reap_retired_parts(repository, loaded).await {
                Ok(loaded) => loaded,
                Err(Error::Conflict) => return stats,
                Err(error) => {
                    tracing::warn!(upload_id = %owner.upload_id, %error, "retired multipart part cleanup failed");
                    stats.record_failure();
                    return stats;
                }
            };
            if matches!(loaded.session.state, State::Open) && now >= loaded.session.expires_seconds
            {
                loaded.session.state = State::Aborted;
                loaded.session.revision = loaded.session.revision.saturating_add(1);
                if let Err(error) = save(repository, &loaded).await {
                    if !matches!(error, Error::Conflict) {
                        tracing::warn!(upload_id = %owner.upload_id, %error, "multipart expiry transition failed");
                        stats.record_failure();
                    }
                    return stats;
                }
                stats.expired = 1;
                loaded = match load(repository, &owner.upload_id).await {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        tracing::warn!(upload_id = %owner.upload_id, %error, "expired multipart reload failed");
                        stats.record_failure();
                        return stats;
                    }
                };
            }
            if !matches!(loaded.session.state, State::Open) {
                loaded = match reap_expired_transfers(repository, loaded, now).await {
                    Ok(loaded) => loaded,
                    Err(Error::Conflict) => return stats,
                    Err(error) => {
                        tracing::warn!(upload_id = %owner.upload_id, %error, "expired multipart transfer cleanup failed");
                        stats.record_failure();
                        return stats;
                    }
                };
            }
            match loaded.session.state {
                State::Completed | State::Aborted => {
                    match cleanup_terminal(repository, &loaded.session).await {
                        Ok(true) => stats.terminal_cleanups = 1,
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(upload_id = %owner.upload_id, %error, "terminal multipart cleanup retry failed");
                            stats.record_failure();
                        }
                    }
                }
                State::Completing => stats.completing.push(loaded),
                State::Open => {}
            }
            stats
        }
        Err(Error::NoSuchUpload) if now >= owner.expires_seconds => {
            if let Err(error) = cleanup_parts(repository, &owner.upload_id).await {
                tracing::warn!(upload_id = %owner.upload_id, %error, "unregistered multipart cleanup failed");
                return SweepStats::failed();
            }
            match release_capacity(repository, &owner.upload_id, &reservation).await {
                Ok(()) => SweepStats {
                    missing_cleanups: 1,
                    ..SweepStats::default()
                },
                Err(error) => {
                    tracing::warn!(upload_id = %owner.upload_id, %error, "unregistered multipart capacity release failed");
                    SweepStats::failed()
                }
            }
        }
        Err(Error::NoSuchUpload) => SweepStats::default(),
        Err(error) => {
            tracing::warn!(upload_id = %owner.upload_id, %error, "multipart state reconciliation failed");
            SweepStats::failed()
        }
    }
}

async fn save(repository: &Repository, loaded: &Loaded) -> Result<()> {
    let bytes = serde_json::to_vec(&loaded.session)?;
    repository
        .store
        .update(
            &state_path(repository, &loaded.session.id),
            Bytes::from(bytes),
            loaded.etag.clone(),
        )
        .await
        .map(drop)
        .map_err(|error| match error {
            crab_storage::StorageError::StateConflict { .. } => Error::Conflict,
            error => Error::Storage(error),
        })
}

fn state_path(repository: &Repository, id: &str) -> object_store::path::Path {
    repository
        .layout
        .repo_path(&format!("s3/multipart/uploads/{id}/state.json"))
}

fn validate_id(id: &str) -> Result<()> {
    if id.len() != 26 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(Error::NoSuchUpload);
    }
    Ok(())
}

#[cfg(test)]
#[path = "multipart_tests.rs"]
mod tests;
