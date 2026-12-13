//! Write-side SlateDB helpers for Crab's remote metadata indexes.
//!
//! Server adapters use canonical file/chunk codecs through this module.
//! One-shot helpers close their own handles; long-lived writers transfer
//! explicit close ownership to their caller.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use object_store::ObjectStore;
use object_store::path::Path as ObjectPath;

use crate::error::{MetadataError, Result};
use crate::key_codec::{
    decode_committed_chunk_key, encode_committed_chunk_head_key, encode_committed_chunk_key,
    encode_committed_content_prefix, encode_committed_file_key, encode_origin_proof_key,
    encode_source_anchor_key,
};
use crate::receipts::{
    CommittedChunkPlacement, CommittedChunkReceipt, OriginReceipt, SourceAnchor,
};
use crate::value_codec::{CommittedFileRecord, encode_committed_file_record};
use crab_xet::xorb::format::{MerkleHash, XorbRef};

const FILE_INDEX_DB_LABEL: &str = "file_index_db";
const CHUNK_INDEX_DB_LABEL: &str = "chunk_index_db";

/// Default L0 target for the global chunk index.
///
/// One high-entropy 5 GiB file produces roughly 32 MiB of compact placement
/// rows. Keeping that generation in one memtable avoids object-store and
/// compaction amplification while SlateDB's backpressure still bounds larger
/// publications.
pub const DEFAULT_CHUNK_INDEX_L0_SST_SIZE_BYTES: u64 = 64 * 1024 * 1024;

/// Remote SlateDB paths for Crab's file and chunk indexes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteIndexConfig {
    /// Object-store path for the repo-scoped `file_index_db`.
    pub file_index_path: String,
    /// Object-store path for the global `chunk_index_db`.
    pub chunk_index_path: String,
}

impl RemoteIndexConfig {
    /// Build index paths for a repository using Crab's default global prefix.
    #[must_use]
    pub fn for_repo(repo_prefix: &str) -> Self {
        Self {
            file_index_path: file_index_path(repo_prefix),
            chunk_index_path: String::from(crate::CHUNK_INDEX_DB_PATH),
        }
    }

    /// Build index paths for a repository and an explicit global prefix.
    #[must_use]
    pub fn for_repo_with_global_prefix(repo_prefix: &str, global_prefix: &str) -> Self {
        Self {
            file_index_path: file_index_path(repo_prefix),
            chunk_index_path: chunk_index_path(global_prefix),
        }
    }
}

fn file_index_path(repo_prefix: &str) -> String {
    format!("{}/file_index_db/", repo_prefix.trim_end_matches('/'))
}

fn chunk_index_path(global_prefix: &str) -> String {
    format!("{}/chunk_index_db/", global_prefix.trim_end_matches('/'))
}

/// Write file-index and chunk-index entries to their remote SlateDB indexes.
///
/// Empty entry sets do not open their corresponding database. Any database
/// opened by this function is closed before the result is returned; when both
/// a write and close fail, the write error is returned. Await this future to
/// completion; dropping it cannot perform asynchronous cleanup.
pub async fn write_index_entries(
    store: Arc<dyn ObjectStore>,
    config: &RemoteIndexConfig,
    file_entries: &[(MerkleHash, CommittedFileRecord)],
    committed_chunk_entries: &[(MerkleHash, CommittedChunkReceipt)],
) -> Result<()> {
    if file_entries.is_empty() && committed_chunk_entries.is_empty() {
        return Ok(());
    }
    let writer = RemoteIndexWriter::open(
        store,
        config,
        !file_entries.is_empty(),
        !committed_chunk_entries.is_empty(),
    )
    .await?;
    let result = writer
        .write_entries(file_entries, committed_chunk_entries)
        .await;
    let close_result = writer.close().await;
    result?;
    close_result
}

/// Long-lived writer for caller-bounded remote index batches.
///
/// Writes buffer data without waiting for durability. Always await [`Self::close`]
/// before reporting publication success, including after a batch error. This
/// writer does not provide an atomic transaction across file and chunk indexes.
pub struct RemoteIndexWriter {
    file_db: Option<slatedb::Db>,
    chunk_db: Option<slatedb::Db>,
}

impl RemoteIndexWriter {
    /// Open only the indexes selected by the caller.
    pub async fn open(
        store: Arc<dyn ObjectStore>,
        config: &RemoteIndexConfig,
        write_files: bool,
        write_chunks: bool,
    ) -> Result<Self> {
        let file_db = if write_files {
            Some(
                open_writer(
                    Arc::clone(&store),
                    &config.file_index_path,
                    FILE_INDEX_DB_LABEL,
                )
                .await?,
            )
        } else {
            None
        };
        let chunk_db = if write_chunks {
            match open_writer(store, &config.chunk_index_path, CHUNK_INDEX_DB_LABEL).await {
                Ok(db) => Some(db),
                Err(error) => {
                    let _ = close_writer(file_db, FILE_INDEX_DB_LABEL).await;
                    return Err(error);
                }
            }
        } else {
            None
        };
        Ok(Self { file_db, chunk_db })
    }

    /// Buffer one caller-bounded batch in the opened databases.
    ///
    /// Nonempty entries require their index to have been selected in [`Self::open`].
    /// An unopened index returns [`MetadataError::Internal`] before either index
    /// is written. Other errors may occur after file entries were buffered;
    /// callers must still close the writer. Success is not a durability barrier.
    pub async fn write_entries(
        &self,
        file_entries: &[(MerkleHash, CommittedFileRecord)],
        committed_chunk_entries: &[(MerkleHash, CommittedChunkReceipt)],
    ) -> Result<()> {
        write_opened_entries(
            self.file_db.as_ref(),
            self.chunk_db.as_ref(),
            file_entries,
            committed_chunk_entries,
        )
        .await
    }

    /// Flush and close every database opened by this writer.
    ///
    /// Both closes are attempted. If both fail, return the file-index error.
    /// Await this future through completion; dropping it cannot finish cleanup.
    pub async fn close(self) -> Result<()> {
        close_opened_writers(self.file_db, self.chunk_db).await
    }
}

/// Read one chunk-index entry from a remote index.
///
/// This is intended for owner-crate tests and diagnostics; normal read paths
/// resolve file reconstruction through the shared read orchestration module.
/// Returns the head candidate when present. Otherwise, scans validated history
/// and selects the greatest (committed generation, placement ID), matching the
/// writer's ordering within a batch. A candidate is not proof of current source
/// visibility or object availability.
pub async fn read_chunk_index_entry(
    store: Arc<dyn ObjectStore>,
    config: &RemoteIndexConfig,
    chunk_hash: &MerkleHash,
) -> Result<Option<XorbRef>> {
    let reader = match open_reader(store, &config.chunk_index_path, CHUNK_INDEX_DB_LABEL).await? {
        Some(reader) => reader,
        None => return Ok(None),
    };
    let result = async {
        let head_key = encode_committed_chunk_head_key(chunk_hash);
        let head = reader
            .get(&head_key)
            .await
            .map_err(|source| MetadataError::SlateDbRead {
                db: CHUNK_INDEX_DB_LABEL.to_owned(),
                source,
            })?;
        if let Some(value) = head.as_deref() {
            let placement = decode_placement(chunk_hash, value, None)?;
            let receipt = resolve_receipt(&reader, placement).await?;
            return Ok(Some(XorbRef {
                xorb_hash: MerkleHash::from(receipt.xorb_hash),
                chunk_index: receipt.chunk_index,
                uncompressed_size: receipt.uncompressed_size,
            }));
        }

        let prefix = encode_committed_content_prefix(chunk_hash);
        let mut rows =
            reader
                .scan_prefix(&prefix, ..)
                .await
                .map_err(|source| MetadataError::SlateDbRead {
                    db: CHUNK_INDEX_DB_LABEL.to_owned(),
                    source,
                })?;
        let mut selected: Option<([u8; 32], CommittedChunkReceipt)> = None;
        while let Some(row) = rows
            .next()
            .await
            .map_err(|source| MetadataError::SlateDbRead {
                db: CHUNK_INDEX_DB_LABEL.to_owned(),
                source,
            })?
        {
            let (key_hash, receipt_id) = decode_committed_chunk_key(&row.key)?;
            if key_hash != *chunk_hash {
                return Err(MetadataError::CorruptObject {
                    path: CHUNK_INDEX_DB_LABEL.to_owned(),
                    reason: "committed chunk prefix returned a different hash".to_owned(),
                });
            }
            let placement = decode_placement(chunk_hash, &row.value, Some(receipt_id))?;
            let receipt = resolve_receipt(&reader, placement).await?;
            // Use the writer's tie-break so removing a head does not change
            // which placement wins among the same batch's immutable rows.
            if selected.as_ref().is_none_or(|(prior_id, prior)| {
                (receipt.committed_generation, receipt_id) > (prior.committed_generation, *prior_id)
            }) {
                selected = Some((receipt_id, receipt));
            }
        }
        Ok(selected.map(|(_, receipt)| XorbRef {
            xorb_hash: MerkleHash::from(receipt.xorb_hash),
            chunk_index: receipt.chunk_index,
            uncompressed_size: receipt.uncompressed_size,
        }))
    }
    .await;
    let close_result = reader
        .close()
        .await
        .map_err(|source| MetadataError::SlateDbClose {
            db: CHUNK_INDEX_DB_LABEL.to_owned(),
            source,
        });

    let value = result?;
    close_result?;
    Ok(value)
}

async fn write_opened_entries(
    file_db: Option<&slatedb::Db>,
    chunk_db: Option<&slatedb::Db>,
    file_entries: &[(MerkleHash, CommittedFileRecord)],
    committed_chunk_entries: &[(MerkleHash, CommittedChunkReceipt)],
) -> Result<()> {
    // Validate both selections before buffering anything: accepting half a batch
    // would hide caller mistakes behind a successful batch result.
    for (opened, has_entries, label) in [
        (
            file_db.is_some(),
            !file_entries.is_empty(),
            FILE_INDEX_DB_LABEL,
        ),
        (
            chunk_db.is_some(),
            !committed_chunk_entries.is_empty(),
            CHUNK_INDEX_DB_LABEL,
        ),
    ] {
        if has_entries && !opened {
            return Err(MetadataError::Internal(format!(
                "{label} was not opened for writing"
            )));
        }
    }

    if let Some(db) = file_db
        && !file_entries.is_empty()
    {
        let mut batch = slatedb::WriteBatch::new();
        for (file_hash, record) in file_entries {
            batch.put(
                encode_committed_file_key(file_hash, record.committed_generation).as_slice(),
                encode_committed_file_record(record).as_slice(),
            );
        }
        db.write(batch)
            .await
            .map(|_| ())
            .map_err(|source| MetadataError::SlateDbWrite {
                db: FILE_INDEX_DB_LABEL.to_owned(),
                source,
            })?;
    }

    if let Some(db) = chunk_db
        && !committed_chunk_entries.is_empty()
    {
        let mut batch = slatedb::WriteBatch::new();
        let mut heads: HashMap<MerkleHash, (u64, CommittedChunkPlacement)> = HashMap::new();
        let mut persisted_proofs = HashSet::new();
        let mut persisted_anchors = HashSet::new();
        for (chunk_hash, receipt) in committed_chunk_entries {
            if MerkleHash::from(receipt.chunk_hash) != *chunk_hash {
                return Err(MetadataError::Internal(
                    "committed chunk receipt key mismatch".to_owned(),
                ));
            }
            receipt.validate(receipt.committed_generation, receipt.shard_index_hash)?;
            let source = receipt.source_anchor();
            let placement = receipt.compact_placement();
            let proof_id = placement.origin_proof_id;
            let anchor_id = placement.source_anchor_id;
            if persisted_proofs.insert(proof_id) {
                let value = serde_json::to_vec(&receipt.origin).map_err(|error| {
                    MetadataError::Internal(format!("origin proof serialize failed: {error}"))
                })?;
                batch.put(
                    encode_origin_proof_key(&proof_id).as_slice(),
                    value.as_slice(),
                );
            }
            if persisted_anchors.insert(anchor_id) {
                let value = serde_json::to_vec(&source).map_err(|error| {
                    MetadataError::Internal(format!("source anchor serialize failed: {error}"))
                })?;
                batch.put(
                    encode_source_anchor_key(&anchor_id).as_slice(),
                    value.as_slice(),
                );
            }
            let value = placement.encode()?;
            batch.put(
                encode_committed_chunk_key(chunk_hash, &placement.placement_id()).as_slice(),
                value.as_slice(),
            );
            let replace = heads.get(chunk_hash).is_none_or(|(generation, prior)| {
                receipt
                    .committed_generation
                    .cmp(generation)
                    .then_with(|| placement.placement_id().cmp(&prior.placement_id()))
                    .is_gt()
            });
            if replace {
                heads.insert(*chunk_hash, (receipt.committed_generation, placement));
            }
        }
        for (chunk_hash, (_, placement)) in heads {
            let value = placement.encode()?;
            batch.put(
                encode_committed_chunk_head_key(&chunk_hash).as_slice(),
                value.as_slice(),
            );
        }
        db.write(batch)
            .await
            .map(|_| ())
            .map_err(|source| MetadataError::SlateDbWrite {
                db: CHUNK_INDEX_DB_LABEL.to_owned(),
                source,
            })?;
    }

    Ok(())
}

fn decode_placement(
    chunk_hash: &MerkleHash,
    value: &[u8],
    expected_receipt_id: Option<[u8; 32]>,
) -> Result<CommittedChunkPlacement> {
    let placement =
        CommittedChunkPlacement::decode(value).map_err(|error| MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: format!("committed chunk placement decode failed: {error}"),
        })?;
    if MerkleHash::from(placement.chunk_hash) != *chunk_hash
        || expected_receipt_id.is_some_and(|expected| placement.placement_id() != expected)
    {
        return Err(MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: "committed chunk key does not match its placement".to_owned(),
        });
    }
    Ok(placement)
}

async fn resolve_receipt(
    reader: &slatedb::DbReader,
    placement: CommittedChunkPlacement,
) -> Result<CommittedChunkReceipt> {
    let proof_key = encode_origin_proof_key(&placement.origin_proof_id);
    let proof = reader
        .get(&proof_key)
        .await
        .map_err(|source| MetadataError::SlateDbRead {
            db: CHUNK_INDEX_DB_LABEL.to_owned(),
            source,
        })?
        .ok_or_else(|| missing_receipt_record("origin proof", placement.origin_proof_id))?;
    let origin: OriginReceipt =
        serde_json::from_slice(&proof).map_err(|error| MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: format!("origin proof decode failed: {error}"),
        })?;
    if origin.proof_id() != placement.origin_proof_id {
        return Err(MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: "origin proof key does not match its value".to_owned(),
        });
    }

    let anchor_key = encode_source_anchor_key(&placement.source_anchor_id);
    let anchor = reader
        .get(&anchor_key)
        .await
        .map_err(|source| MetadataError::SlateDbRead {
            db: CHUNK_INDEX_DB_LABEL.to_owned(),
            source,
        })?
        .ok_or_else(|| missing_receipt_record("source anchor", placement.source_anchor_id))?;
    let source: SourceAnchor =
        serde_json::from_slice(&anchor).map_err(|error| MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: format!("source anchor decode failed: {error}"),
        })?;
    if source.anchor_id() != placement.source_anchor_id {
        return Err(MetadataError::CorruptObject {
            path: CHUNK_INDEX_DB_LABEL.to_owned(),
            reason: "source anchor key does not match its value".to_owned(),
        });
    }
    CommittedChunkReceipt::from_compact(placement, origin, source)
}

fn missing_receipt_record(kind: &str, _id: [u8; 32]) -> MetadataError {
    MetadataError::CorruptObject {
        path: CHUNK_INDEX_DB_LABEL.to_owned(),
        reason: format!("compact committed chunk references missing {kind}"),
    }
}

async fn open_writer(
    store: Arc<dyn ObjectStore>,
    path: &str,
    db: &'static str,
) -> Result<slatedb::Db> {
    let fresh = match open_reader(Arc::clone(&store), path, db).await? {
        None => true,
        Some(reader) => {
            let key = crate::key_codec::encode_system_key(crate::key_codec::SYS_FORMAT_VERSION);
            let validation = async {
                let value =
                    reader
                        .get(&key)
                        .await
                        .map_err(|source| MetadataError::SlateDbRead {
                            db: db.to_owned(),
                            source,
                        })?;
                validate_writer_format(value.as_deref(), db)
            }
            .await;
            let close = reader
                .close()
                .await
                .map_err(|source| MetadataError::SlateDbClose {
                    db: db.to_owned(),
                    source,
                });
            validation?;
            close?;
            false
        }
    };
    let l0_sst_size_bytes = usize::try_from(DEFAULT_CHUNK_INDEX_L0_SST_SIZE_BYTES)
        .map_err(|error| MetadataError::Internal(format!("L0 SST size unsupported: {error}")))?;
    let settings = slatedb::config::Settings {
        // Publication owns the final close barrier. Timer flushes turn bounded
        // replay batches into one remote WAL object each without making the
        // pre-visibility result any safer.
        flush_interval: None,
        l0_sst_size_bytes,
        ..slatedb::config::Settings::default()
    };
    let writer = slatedb::Db::builder(ObjectPath::from(path), store)
        .with_settings(settings)
        .with_db_cache(crate::default_slatedb_cache(), 0)
        .build()
        .await
        .map_err(|source| MetadataError::SlateDbOpen {
            db: db.to_owned(),
            path: path.to_owned(),
            source,
        })?;
    if fresh {
        let initialized = async {
            let key = crate::key_codec::encode_system_key(crate::key_codec::SYS_FORMAT_VERSION);
            let value = writer
                .get(&key)
                .await
                .map_err(|source| MetadataError::SlateDbRead {
                    db: db.to_owned(),
                    source,
                })?;
            if let Some(value) = value {
                return validate_writer_format(Some(&value), db);
            }
            let mut batch = slatedb::WriteBatch::new();
            batch.put(key, crate::key_codec::METADB_FORMAT_VERSION.to_le_bytes());
            writer
                .write(batch)
                .await
                .map(|_| ())
                .map_err(|source| MetadataError::SlateDbWrite {
                    db: db.to_owned(),
                    source,
                })
        }
        .await;
        if let Err(error) = initialized {
            let _ = close_writer(Some(writer), db).await;
            return Err(error);
        }
    }
    Ok(writer)
}

fn validate_writer_format(value: Option<&[u8]>, db: &str) -> Result<()> {
    if value
        != Some(
            crate::key_codec::METADB_FORMAT_VERSION
                .to_le_bytes()
                .as_slice(),
        )
    {
        return Err(MetadataError::CorruptObject {
            path: db.to_owned(),
            reason: "metadata database is missing or has an unsupported canonical format marker"
                .to_owned(),
        });
    }
    Ok(())
}

async fn open_reader(
    store: Arc<dyn ObjectStore>,
    path: &str,
    db: &'static str,
) -> Result<Option<slatedb::DbReader>> {
    match slatedb::DbReader::builder(ObjectPath::from(path), store)
        .with_db_cache(crate::default_slatedb_cache(), 0)
        .build()
        .await
    {
        Ok(reader) => Ok(Some(reader)),
        Err(source) if is_manifest_missing(&source) => Ok(None),
        Err(source) => Err(MetadataError::SlateDbOpen {
            db: db.to_owned(),
            path: path.to_owned(),
            source,
        }),
    }
}

async fn close_opened_writers(
    file_db: Option<slatedb::Db>,
    chunk_db: Option<slatedb::Db>,
) -> Result<()> {
    let file_result = close_writer(file_db, FILE_INDEX_DB_LABEL).await;
    let chunk_result = close_writer(chunk_db, CHUNK_INDEX_DB_LABEL).await;

    file_result?;
    chunk_result
}

async fn close_writer(db: Option<slatedb::Db>, label: &'static str) -> Result<()> {
    let Some(db) = db else {
        return Ok(());
    };
    db.close()
        .await
        .map_err(|source| MetadataError::SlateDbClose {
            db: label.to_owned(),
            source,
        })
}

fn is_manifest_missing(err: &slatedb::Error) -> bool {
    if !matches!(err.kind(), slatedb::ErrorKind::Data) {
        return false;
    }
    err.to_string()
        .contains("failed to find latest transactional object")
}

#[cfg(test)]
#[path = "remote_index_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "remote_index_format_tests.rs"]
mod format_tests;
