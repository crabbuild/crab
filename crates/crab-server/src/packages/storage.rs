use std::{ops::Range, path::PathBuf};

use axum::body::Body;
use bytes::Bytes;
use crab_storage::{StorageError, Store, store::StorageByteStream};
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use super::xet::{self, DEFAULT_XET_MIN_BLOB_BYTES, XetCoordinator};
use crate::{
    cells::package_registry::blobs::BlobStorageKind,
    local_disk::{self, LocalStaging, StagingDirectory},
};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_BLOB_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub(crate) const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const IN_MEMORY_LIMIT: usize = 4 * 1024 * 1024;
const MULTIPART_THRESHOLD: u64 = 8 * 1024 * 1024;
const MULTIPART_PART_BYTES: usize = 8 * 1024 * 1024;
const INITIAL_SPOOL_RESERVE: u64 = 16 * 1024 * 1024;
const SPOOL_WRITE_BUFFER_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub(crate) struct PackageStorageRoot {
    pub store: Store,
    pub prefix: String,
    pub xet_enabled: bool,
    pub xet_min_blob_bytes: u64,
    xet: std::sync::Arc<XetCoordinator>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PackageStorageError {
    #[error("payload exceeds the {limit}-byte limit")]
    TooLarge { limit: u64 },
    #[error("local staging capacity is busy")]
    Busy,
    #[error("upload cancelled")]
    Cancelled,
    #[error("declared digest {expected} did not match uploaded digest {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("uploaded body could not be read")]
    BodyRead,
    #[error("package object not found")]
    NotFound,
    #[error("package object storage failed")]
    Storage(#[from] StorageError),
    #[error("local staging I/O failed")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub(crate) struct StagedObject {
    pub locator_id: Uuid,
    pub digest: String,
    pub size: u64,
    pub storage_kind: BlobStorageKind,
}

#[derive(Debug, Clone)]
pub(crate) struct StagedPart {
    pub object_key: String,
    pub sha256_hex: String,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RangeParseError {
    Unsatisfiable { total: u64 },
}

struct SpoolWriter {
    staging: StagingDirectory,
    path: PathBuf,
    file: tokio::io::BufWriter<tokio::fs::File>,
    reserved: u64,
    written: u64,
}

impl SpoolWriter {
    async fn create(
        local_staging: &LocalStaging,
        initial_reserve: u64,
        cancel: &CancellationToken,
    ) -> Result<Self, PackageStorageError> {
        let reserve = initial_reserve.max(INITIAL_SPOOL_RESERVE);
        let staging = local_staging
            .create(reserve, cancel)
            .await
            .map_err(map_staging_err)?;
        let path = staging.path().join("payload");
        let file = tokio::fs::File::create(&path).await?;
        Ok(Self {
            staging,
            path,
            file: tokio::io::BufWriter::with_capacity(SPOOL_WRITE_BUFFER_BYTES, file),
            reserved: reserve,
            written: 0,
        })
    }

    async fn write(
        &mut self,
        local_staging: &LocalStaging,
        bytes: &[u8],
    ) -> Result<(), PackageStorageError> {
        let next =
            self.written
                .checked_add(bytes.len() as u64)
                .ok_or(PackageStorageError::TooLarge {
                    limit: MAX_BLOB_BYTES,
                })?;
        if next > self.reserved {
            let desired = next.max(self.reserved.saturating_add(local_disk::RESERVATION_GROWTH));
            local_staging
                .resize(self.staging.reservation(), desired)
                .map_err(map_staging_err)?;
            self.reserved = desired;
        }
        self.file.write_all(bytes).await?;
        self.written = next;
        Ok(())
    }

    async fn finish(mut self) -> Result<(StagingDirectory, PathBuf), PackageStorageError> {
        self.file.flush().await?;
        Ok((self.staging, self.path))
    }
}

enum SpooledPayload {
    Memory(Bytes),
    File {
        _staging: StagingDirectory,
        path: PathBuf,
    },
}

struct HashedPayload {
    payload: SpooledPayload,
    size: u64,
    sha256_hex: String,
    blake3: [u8; 32],
}

impl PackageStorageRoot {
    pub(crate) fn new(store: Store, prefix: String) -> Self {
        Self {
            store,
            prefix,
            xet_enabled: true,
            xet_min_blob_bytes: DEFAULT_XET_MIN_BLOB_BYTES,
            xet: std::sync::Arc::new(XetCoordinator::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_xet_config(mut self, enabled: bool, min_blob_bytes: u64) -> Self {
        self.xet_enabled = enabled;
        self.xet_min_blob_bytes = min_blob_bytes;
        self
    }

    #[cfg(test)]
    pub(crate) async fn clear_xet_caches(&self) {
        self.xet.clear_caches().await;
    }

    #[cfg(test)]
    pub(crate) fn last_xet_stats(&self) -> Option<xet::XetIngestStats> {
        self.xet.last_stats()
    }

    pub(crate) fn blob_path(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
    ) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/.crab/packages/{}/g{}/blobs/{}",
            self.prefix,
            registry_id.simple(),
            storage_generation,
            locator_id.simple()
        ))
    }

    pub(crate) fn manifest_path(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
    ) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/.crab/packages/{}/g{}/manifests/{}",
            self.prefix,
            registry_id.simple(),
            storage_generation,
            locator_id.simple()
        ))
    }

    fn upload_part_relative_key(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        upload_id: Uuid,
        part_seq: u64,
    ) -> String {
        // Concurrent PATCH requests stage before offset arbitration. Each
        // loser must be able to discard its bytes without touching the winner.
        let attempt = Uuid::now_v7().simple();
        format!(
            "{}/.crab/packages/{}/g{}/uploads/{}/{part_seq:08}-{attempt}",
            self.prefix,
            registry_id.simple(),
            storage_generation,
            upload_id.simple()
        )
    }

    pub(crate) async fn stage_body_to_blob(
        &self,
        local_staging: &LocalStaging,
        cancel: &CancellationToken,
        registry_id: Uuid,
        storage_generation: u64,
        body: Body,
        expected_digest: Option<&str>,
    ) -> Result<StagedObject, PackageStorageError> {
        if self.xet_enabled {
            let stream = body
                .into_data_stream()
                .map_err(|_| PackageStorageError::BodyRead);
            return self
                .stage_stream_auto_xet(
                    local_staging,
                    cancel,
                    registry_id,
                    storage_generation,
                    stream,
                    expected_digest,
                )
                .await;
        }
        let hashed = spool_body(local_staging, cancel, body, MAX_BLOB_BYTES).await?;
        let digest = format!("sha256:{}", hashed.sha256_hex);
        if let Some(expected) = expected_digest
            && expected != digest
        {
            return Err(PackageStorageError::DigestMismatch {
                expected: expected.to_owned(),
                actual: digest,
            });
        }
        let locator_id = Uuid::now_v7();
        let path = self.blob_path(registry_id, storage_generation, locator_id);
        self.write_hashed_payload(&path, &hashed, cancel).await?;
        Ok(StagedObject {
            locator_id,
            digest,
            size: hashed.size,
            storage_kind: BlobStorageKind::Whole,
        })
    }

    pub(crate) async fn stage_upload_part(
        &self,
        local_staging: &LocalStaging,
        cancel: &CancellationToken,
        registry_id: Uuid,
        storage_generation: u64,
        upload_id: Uuid,
        part_seq: u64,
        body: Body,
    ) -> Result<StagedPart, PackageStorageError> {
        let hashed = spool_body(local_staging, cancel, body, MAX_BLOB_BYTES).await?;
        let object_key =
            self.upload_part_relative_key(registry_id, storage_generation, upload_id, part_seq);
        let path = ObjectPath::from(object_key.clone());
        self.write_hashed_payload(&path, &hashed, cancel).await?;
        Ok(StagedPart {
            object_key,
            sha256_hex: hashed.sha256_hex,
            length: hashed.size,
        })
    }

    pub(crate) async fn assemble_upload_parts(
        &self,
        local_staging: &LocalStaging,
        cancel: &CancellationToken,
        registry_id: Uuid,
        storage_generation: u64,
        part_object_keys: &[String],
        final_body: Body,
        expected_digest: &str,
    ) -> Result<StagedObject, PackageStorageError> {
        if self.xet_enabled {
            let store = self.store.clone();
            let keys: Vec<ObjectPath> = part_object_keys
                .iter()
                .map(|key| ObjectPath::from(key.clone()))
                .collect();
            let part_stream: std::pin::Pin<
                Box<dyn futures_util::Stream<Item = Result<Bytes, PackageStorageError>> + Send>,
            > = Box::pin(futures_util::stream::try_unfold(
                (store, keys.into_iter(), None::<StorageByteStream>),
                |(store, mut keys, mut current)| async move {
                    loop {
                        if let Some(stream) = current.as_mut()
                            && let Some(chunk) = stream.next().await
                        {
                            return Ok(Some((
                                chunk.map_err(map_storage_err)?,
                                (store, keys, current),
                            )));
                        }
                        let Some(next_key) = keys.next() else {
                            return Ok(None);
                        };
                        let (_, _, next_stream) = store
                            .get_stream(&next_key, None)
                            .await
                            .map_err(map_storage_err)?;
                        current = Some(next_stream);
                    }
                },
            ));
            let final_stream = final_body
                .into_data_stream()
                .map_err(|_| PackageStorageError::BodyRead);
            let combined = Box::pin(part_stream.chain(final_stream));
            return self
                .stage_stream_auto_xet(
                    local_staging,
                    cancel,
                    registry_id,
                    storage_generation,
                    combined,
                    Some(expected_digest),
                )
                .await;
        }
        let mut sha = Sha256::new();
        let mut b3 = blake3::Hasher::new();
        let mut size: u64 = 0;
        let mut memory: Option<Vec<u8>> = Some(Vec::new());
        let mut spool: Option<SpoolWriter> = None;

        for key in part_object_keys {
            let (_, _, mut stream) = self
                .store
                .get_stream(&ObjectPath::from(key.clone()), None)
                .await
                .map_err(map_storage_err)?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(map_storage_err)?;
                append_chunk(
                    local_staging,
                    cancel,
                    &chunk,
                    MAX_BLOB_BYTES,
                    &mut size,
                    &mut sha,
                    &mut b3,
                    &mut memory,
                    &mut spool,
                )
                .await?;
            }
        }

        let mut stream = final_body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| PackageStorageError::BodyRead)?;
            append_chunk(
                local_staging,
                cancel,
                &chunk,
                MAX_BLOB_BYTES,
                &mut size,
                &mut sha,
                &mut b3,
                &mut memory,
                &mut spool,
            )
            .await?;
        }

        let sha256_hex = hex_lower(&sha.finalize());
        let digest = format!("sha256:{sha256_hex}");
        if digest != expected_digest {
            return Err(PackageStorageError::DigestMismatch {
                expected: expected_digest.to_owned(),
                actual: digest,
            });
        }
        let payload = match spool {
            Some(writer) => {
                let (staging, path) = writer.finish().await?;
                SpooledPayload::File {
                    _staging: staging,
                    path,
                }
            }
            None => SpooledPayload::Memory(Bytes::from(memory.unwrap_or_default())),
        };
        let hashed = HashedPayload {
            payload,
            size,
            sha256_hex,
            blake3: *b3.finalize().as_bytes(),
        };
        let locator_id = Uuid::now_v7();
        let path = self.blob_path(registry_id, storage_generation, locator_id);
        self.write_hashed_payload(&path, &hashed, cancel).await?;
        Ok(StagedObject {
            locator_id,
            digest,
            size,
            storage_kind: BlobStorageKind::Whole,
        })
    }

    async fn stage_stream_auto_xet<S>(
        &self,
        local_staging: &LocalStaging,
        cancel: &CancellationToken,
        registry_id: Uuid,
        storage_generation: u64,
        mut stream: S,
        expected_digest: Option<&str>,
    ) -> Result<StagedObject, PackageStorageError>
    where
        S: futures_util::Stream<Item = std::result::Result<Bytes, PackageStorageError>>
            + Send
            + Unpin,
    {
        let mut prefix_batches = Vec::new();
        let mut prefix_size: u64 = 0;

        while let Some(chunk_res) = stream.next().await {
            if cancel.is_cancelled() {
                return Err(PackageStorageError::Cancelled);
            }
            let chunk = chunk_res?;
            if chunk.is_empty() {
                continue;
            }
            prefix_size = prefix_size.checked_add(chunk.len() as u64).ok_or(
                PackageStorageError::TooLarge {
                    limit: MAX_BLOB_BYTES,
                },
            )?;
            prefix_batches.push(chunk);
            if prefix_size > self.xet_min_blob_bytes {
                return xet::ingest_xet_stream(
                    &self.store,
                    &self.prefix,
                    &self.xet,
                    cancel,
                    registry_id,
                    storage_generation,
                    prefix_batches,
                    stream,
                    expected_digest,
                )
                .await;
            }
        }

        // Small blob (<= xet_min_blob_bytes): store directly as a compact whole object.
        let mut sha = Sha256::new();
        let mut b3 = blake3::Hasher::new();
        let mut memory: Option<Vec<u8>> = Some(Vec::with_capacity(prefix_size as usize));
        let mut spool: Option<SpoolWriter> = None;
        let mut size: u64 = 0;
        for batch in prefix_batches {
            append_chunk(
                local_staging,
                cancel,
                &batch,
                MAX_BLOB_BYTES,
                &mut size,
                &mut sha,
                &mut b3,
                &mut memory,
                &mut spool,
            )
            .await?;
        }
        let digest = format!("sha256:{}", hex_lower(&sha.finalize()));
        if let Some(expected) = expected_digest
            && expected != digest
        {
            return Err(PackageStorageError::DigestMismatch {
                expected: expected.to_owned(),
                actual: digest,
            });
        }
        let payload = match spool {
            Some(writer) => {
                let (staging, path) = writer.finish().await?;
                SpooledPayload::File {
                    _staging: staging,
                    path,
                }
            }
            None => SpooledPayload::Memory(Bytes::from(memory.unwrap_or_default())),
        };
        let hashed = HashedPayload {
            payload,
            size,
            sha256_hex: String::new(),
            blake3: *b3.finalize().as_bytes(),
        };
        let locator_id = Uuid::now_v7();
        let path = self.blob_path(registry_id, storage_generation, locator_id);
        self.write_hashed_payload(&path, &hashed, cancel).await?;
        Ok(StagedObject {
            locator_id,
            digest,
            size,
            storage_kind: BlobStorageKind::Whole,
        })
    }

    pub(crate) async fn write_manifest(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        raw_bytes: Bytes,
    ) -> Result<StagedObject, PackageStorageError> {
        if raw_bytes.len() > MAX_MANIFEST_BYTES {
            return Err(PackageStorageError::TooLarge {
                limit: MAX_MANIFEST_BYTES as u64,
            });
        }
        let digest = format!("sha256:{}", hex_lower(&Sha256::digest(&raw_bytes)));
        let size = raw_bytes.len() as u64;
        let locator_id = Uuid::now_v7();
        let path = self.manifest_path(registry_id, storage_generation, locator_id);
        self.store.create_strict(&path, raw_bytes).await?;
        Ok(StagedObject {
            locator_id,
            digest,
            size,
            storage_kind: BlobStorageKind::Whole,
        })
    }

    pub(crate) async fn read_manifest(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
    ) -> Result<Bytes, PackageStorageError> {
        let path = self.manifest_path(registry_id, storage_generation, locator_id);
        let (bytes, _) = self
            .store
            .get_with_etag_bounded(&path, MAX_MANIFEST_BYTES as u64)
            .await
            .map_err(map_storage_err)?;
        Ok(bytes)
    }

    pub(crate) async fn read_blob(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
        storage_kind: BlobStorageKind,
        range: Option<Range<u64>>,
    ) -> Result<(u64, Range<u64>, StorageByteStream), PackageStorageError> {
        match storage_kind {
            BlobStorageKind::Whole => {
                let path = self.blob_path(registry_id, storage_generation, locator_id);
                let (meta, actual_range, stream) = self
                    .store
                    .get_stream(&path, range)
                    .await
                    .map_err(map_storage_err)?;
                Ok((meta.size, actual_range, stream))
            }
            BlobStorageKind::Xet => {
                xet::read_xet_blob(
                    &self.store,
                    &self.prefix,
                    &self.xet,
                    registry_id,
                    storage_generation,
                    locator_id,
                    range,
                )
                .await
            }
        }
    }

    pub(crate) async fn read_blob_bounded(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
        storage_kind: BlobStorageKind,
        max_bytes: usize,
    ) -> Result<Option<Bytes>, PackageStorageError> {
        let (total, _range, mut stream) = self
            .read_blob(
                registry_id,
                storage_generation,
                locator_id,
                storage_kind,
                None,
            )
            .await?;
        if total > max_bytes as u64 {
            return Ok(None);
        }
        let mut out = Vec::with_capacity(total as usize);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Ok(None);
            }
            out.extend_from_slice(&chunk);
        }
        Ok(Some(Bytes::from(out)))
    }

    pub(crate) async fn read_xet_recipe_summary(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
    ) -> Result<xet::XetRecipeSummary, PackageStorageError> {
        xet::read_recipe_summary(
            &self.store,
            &self.prefix,
            registry_id,
            storage_generation,
            locator_id,
        )
        .await
    }

    pub(crate) async fn delete_keys_best_effort(&self, keys: &[String]) {
        for key in keys {
            let _ = self.store.delete(&ObjectPath::from(key.clone())).await;
        }
    }

    pub(crate) async fn delete_blob_best_effort(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
        storage_kind: BlobStorageKind,
    ) {
        match storage_kind {
            BlobStorageKind::Whole => {
                let path = self.blob_path(registry_id, storage_generation, locator_id);
                let _ = self.store.delete(&path).await;
            }
            BlobStorageKind::Xet => {
                xet::delete_recipe_best_effort(
                    &self.store,
                    &self.prefix,
                    registry_id,
                    storage_generation,
                    locator_id,
                )
                .await;
            }
        }
    }

    pub(crate) async fn delete_manifest_best_effort(
        &self,
        registry_id: Uuid,
        storage_generation: u64,
        locator_id: Uuid,
    ) {
        let path = self.manifest_path(registry_id, storage_generation, locator_id);
        let _ = self.store.delete(&path).await;
    }

    async fn write_hashed_payload(
        &self,
        path: &ObjectPath,
        hashed: &HashedPayload,
        cancel: &CancellationToken,
    ) -> Result<(), PackageStorageError> {
        match &hashed.payload {
            SpooledPayload::Memory(bytes) => {
                self.store.create_strict(path, bytes.clone()).await?;
            }
            SpooledPayload::File { path: file, .. } => {
                if hashed.size <= MULTIPART_THRESHOLD {
                    let bytes = tokio::fs::read(file).await?;
                    self.store.create_strict(path, Bytes::from(bytes)).await?;
                } else {
                    self.store
                        .put_multipart_file_retry(
                            path,
                            file,
                            hashed.size,
                            hashed.blake3,
                            MULTIPART_PART_BYTES,
                            cancel,
                            None,
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn parse_single_byte_range(
    header: &str,
    total: u64,
) -> Result<Option<Range<u64>>, RangeParseError> {
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return Ok(None);
    };
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if total == 0 {
        return Err(RangeParseError::Unsatisfiable { total });
    }
    if start_raw.is_empty() {
        let Ok(suffix) = end_raw.parse::<u64>() else {
            return Ok(None);
        };
        if suffix == 0 {
            return Err(RangeParseError::Unsatisfiable { total });
        }
        let start = total.saturating_sub(suffix);
        return Ok(Some(start..total));
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return Ok(None);
    };
    if start >= total {
        return Err(RangeParseError::Unsatisfiable { total });
    }
    if end_raw.is_empty() {
        return Ok(Some(start..total));
    }
    let Ok(end_inclusive) = end_raw.parse::<u64>() else {
        return Ok(None);
    };
    if end_inclusive < start {
        return Err(RangeParseError::Unsatisfiable { total });
    }
    let end = end_inclusive.min(total - 1) + 1;
    Ok(Some(start..end))
}

async fn spool_body(
    local_staging: &LocalStaging,
    cancel: &CancellationToken,
    body: Body,
    limit: u64,
) -> Result<HashedPayload, PackageStorageError> {
    let mut sha = Sha256::new();
    let mut b3 = blake3::Hasher::new();
    let mut size: u64 = 0;
    let mut memory: Option<Vec<u8>> = Some(Vec::new());
    let mut spool: Option<SpoolWriter> = None;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| PackageStorageError::BodyRead)?;
        append_chunk(
            local_staging,
            cancel,
            &chunk,
            limit,
            &mut size,
            &mut sha,
            &mut b3,
            &mut memory,
            &mut spool,
        )
        .await?;
    }
    let payload = match spool {
        Some(writer) => {
            let (staging, path) = writer.finish().await?;
            SpooledPayload::File {
                _staging: staging,
                path,
            }
        }
        None => SpooledPayload::Memory(Bytes::from(memory.unwrap_or_default())),
    };
    Ok(HashedPayload {
        payload,
        size,
        sha256_hex: hex_lower(&sha.finalize()),
        blake3: *b3.finalize().as_bytes(),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "streaming helper updates active hashers and memory-to-disk spill state together"
)]
async fn append_chunk(
    local_staging: &LocalStaging,
    cancel: &CancellationToken,
    chunk: &[u8],
    limit: u64,
    size: &mut u64,
    sha: &mut Sha256,
    b3: &mut blake3::Hasher,
    memory: &mut Option<Vec<u8>>,
    spool: &mut Option<SpoolWriter>,
) -> Result<(), PackageStorageError> {
    if cancel.is_cancelled() {
        return Err(PackageStorageError::Cancelled);
    }
    let next = size
        .checked_add(chunk.len() as u64)
        .ok_or(PackageStorageError::TooLarge { limit })?;
    if next > limit {
        return Err(PackageStorageError::TooLarge { limit });
    }
    sha.update(chunk);
    b3.update(chunk);
    if let Some(writer) = spool.as_mut() {
        writer.write(local_staging, chunk).await?;
    } else if let Some(buf) = memory.as_mut() {
        if buf.len().saturating_add(chunk.len()) <= IN_MEMORY_LIMIT {
            buf.extend_from_slice(chunk);
        } else {
            let mut writer =
                SpoolWriter::create(local_staging, next.max(INITIAL_SPOOL_RESERVE), cancel).await?;
            writer.write(local_staging, buf).await?;
            writer.write(local_staging, chunk).await?;
            *memory = None;
            *spool = Some(writer);
        }
    }
    *size = next;
    Ok(())
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn map_staging_err(error: local_disk::Error) -> PackageStorageError {
    match error {
        local_disk::Error::TooLarge => PackageStorageError::TooLarge {
            limit: MAX_BLOB_BYTES,
        },
        local_disk::Error::Busy(_) => PackageStorageError::Busy,
        local_disk::Error::Cancelled => PackageStorageError::Cancelled,
        local_disk::Error::Io(err) => PackageStorageError::Io(err),
        local_disk::Error::Worker(_) => PackageStorageError::Busy,
    }
}

fn map_storage_err(error: StorageError) -> PackageStorageError {
    match error {
        StorageError::NotFound { .. } => PackageStorageError::NotFound,
        other => PackageStorageError::Storage(other),
    }
}
