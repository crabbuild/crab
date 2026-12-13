//! Per-repo generation-pinned committed file-to-shard membership.
//!
//! Owns an `Arc<Db>` (the session-lazy-opened SlateDB for this repo's
//! `file_index_db`). The store is cheap-cloneable; callers that need to
//! keep a handle across a long-lived struct can `.clone()` without
//! re-opening anything.
//!
//! # Key and value encoding
//!
//! Committed rows are keyed by file hash and manifest generation.

use std::collections::HashSet;
use std::sync::Arc;

use bytes::Bytes;

use crate::core::error::{CrabError, Result};
use crate::metadata::metadb::db::Db;
use crate::metadata::metadb::transaction::{DbTarget, Transaction};
#[cfg(test)]
use crab_metadata::key_codec::encode_content_key;
use crab_metadata::key_codec::{
    PREFIX_COMMITTED, decode_committed_file_key, encode_committed_content_prefix,
    encode_committed_file_key,
};
use crab_metadata::value_codec::{
    CommittedFileRecord, decode_committed_file_record, encode_committed_file_record,
};
use crab_xet::hash::MerkleHash;

/// Logical database label used in error payloads and structured logs.
pub(crate) const DB_LABEL: &str = "file_index_db";

/// Cheap-cloneable owning accessor over the per-repo `file_index_db`.
///
/// Constructed by [`MetaDb::file_index`] once the underlying
/// [`Db`] handle has been lazy-opened.
///
/// [`MetaDb::file_index`]: crate::metadata::metadb::MetaDb::file_index
#[derive(Clone)]
pub struct FileIndexStore {
    db: Arc<Db>,
}

impl FileIndexStore {
    /// Wrap a shared [`Db`] handle for point-only access.
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Look up one file hash.
    ///
    /// Returns `Ok(Some(shard_hash))` on a hit, `Ok(None)` on a miss,
    /// and `MetaDbError::Read` on SlateDB IO failure. A stored value
    /// whose length is not exactly 32 bytes is reported as
    /// `MetaDbError::CorruptValue`.
    #[cfg(test)]
    pub async fn get_legacy(&self, file_hash: &MerkleHash) -> Result<Option<MerkleHash>> {
        let key = encode_content_key(file_hash);
        let raw = self.db.get(&key).await?;
        decode_legacy_value(&key, raw.as_deref())
    }

    /// Look up several file hashes in bounded parallel fan-out.
    ///
    /// Returns a `Vec` aligned with the input. Under the hood this
    /// delegates to [`Db::get_batch`], which preserves input order
    /// and caps in-flight reads.
    #[cfg(test)]
    pub async fn get_legacy_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<MerkleHash>>> {
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }

        let keys: Vec<Bytes> = file_hashes
            .iter()
            .map(|hash| Bytes::copy_from_slice(&encode_content_key(hash)))
            .collect();
        let raw = self.db.get_batch(&keys).await?;

        let mut out = Vec::with_capacity(raw.len());
        for (idx, value) in raw.into_iter().enumerate() {
            let key_bytes: [u8; crab_metadata::key_codec::CONTENT_KEY_LEN] = keys[idx]
                .as_ref()
                .try_into()
                .expect("encode_content_key produced a 33-byte key");
            out.push(decode_legacy_value(&key_bytes, value.as_deref())?);
        }
        Ok(out)
    }

    /// Look up generation-pinned committed records; legacy values are corrupt.
    pub async fn get_committed_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<CommittedFileRecord>>> {
        self.get_committed_batch_at(file_hashes, u64::MAX).await
    }

    /// Return the newest committed record visible at `base_generation`.
    pub async fn get_committed_batch_at(
        &self,
        file_hashes: &[MerkleHash],
        base_generation: u64,
    ) -> Result<Vec<Option<CommittedFileRecord>>> {
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity(file_hashes.len());
        for file_hash in file_hashes {
            let prefix = encode_committed_content_prefix(file_hash);
            let mut rows = self.db.scan_prefix(&prefix).await?;
            let mut selected: Option<CommittedFileRecord> = None;
            while let Some(row) = rows.next().await.map_err(|source| {
                CrabError::from(crate::core::error::MetaDbError::Read {
                    db: DB_LABEL.to_owned(),
                    prefix: String::from("<committed-file>"),
                    source,
                })
            })? {
                let (key_hash, key_generation) = decode_committed_file_key(&row.key)
                    .map_err(|error| super::map_value_codec_error(error, DB_LABEL, &row.key))?;
                if key_hash != *file_hash {
                    return Err(CrabError::Internal(
                        "committed file-index prefix scan returned a different hash".to_owned(),
                    ));
                }
                let record = decode_committed_file_record(&row.value)
                    .map_err(|error| super::map_value_codec_error(error, DB_LABEL, &row.key))?;
                if record.committed_generation != key_generation {
                    return Err(CrabError::Internal(format!(
                        "committed file-index key generation {key_generation} does not match value generation {}",
                        record.committed_generation
                    )));
                }
                if key_generation <= base_generation {
                    selected = Some(record);
                }
            }
            out.push(selected);
        }
        Ok(out)
    }

    /// Record a `file_hash → shard_hash` put into the transaction.
    /// The SlateDB write happens on [`MetaDb::commit`].
    ///
    /// [`MetaDb::commit`]: crate::metadata::metadb::MetaDb::commit
    #[cfg(test)]
    pub fn save_legacy(
        &self,
        txn: &mut Transaction,
        file_hash: &MerkleHash,
        shard_hash: &MerkleHash,
    ) {
        let key = Bytes::copy_from_slice(&encode_content_key(file_hash));
        let value_bytes = crab_metadata::value_codec::encode_file_index_value(shard_hash);
        let value = Bytes::copy_from_slice(&value_bytes);
        txn.put(DbTarget::FileIndex, key, value);
    }

    /// Record a batch of puts into the transaction in appearance order.
    #[cfg(test)]
    pub fn save_legacy_batch(&self, txn: &mut Transaction, entries: &[(MerkleHash, MerkleHash)]) {
        for (file_hash, shard_hash) in entries {
            self.save_legacy(txn, file_hash, shard_hash);
        }
    }

    /// Record generation-pinned file records in one transaction.
    pub fn save_committed_batch(
        &self,
        txn: &mut Transaction,
        entries: &[(MerkleHash, CommittedFileRecord)],
    ) {
        for (file_hash, record) in entries {
            txn.put(
                DbTarget::FileIndex,
                Bytes::copy_from_slice(&encode_committed_file_key(
                    file_hash,
                    record.committed_generation,
                )),
                Bytes::copy_from_slice(&encode_committed_file_record(record)),
            );
        }
    }

    /// Record a delete into the transaction.
    #[cfg(test)]
    pub(crate) fn delete_legacy(&self, txn: &mut Transaction, file_hash: &MerkleHash) {
        let key = Bytes::copy_from_slice(&encode_content_key(file_hash));
        txn.delete(DbTarget::FileIndex, key);
    }

    /// Remove unreferenced rows from one first-byte hash partition.
    pub(crate) async fn gc_unreferenced_committed_prefix(
        &self,
        prefix: &[u8],
        referenced: &HashSet<MerkleHash>,
        dry_run: bool,
        batch_size: usize,
    ) -> Result<u64> {
        let mut rows = self.db.scan_prefix(prefix).await?;
        let mut batch = slatedb::WriteBatch::new();
        let mut pending = 0usize;
        let mut removed = 0u64;

        while let Some(row) = rows.next().await.map_err(|source| {
            CrabError::from(crate::core::error::MetaDbError::Read {
                db: DB_LABEL.to_owned(),
                prefix: String::from("<committed-file-gc>"),
                source,
            })
        })? {
            let (file_hash, _) = decode_committed_file_key(&row.key)
                .map_err(|error| super::map_value_codec_error(error, DB_LABEL, &row.key))?;
            if referenced.contains(&file_hash) {
                continue;
            }

            removed += 1;
            if dry_run {
                continue;
            }
            batch.delete(row.key.as_ref());
            pending += 1;
            if pending >= batch_size.max(1) {
                self.db.write(batch).await?;
                batch = slatedb::WriteBatch::new();
                pending = 0;
            }
        }

        if pending > 0 {
            self.db.write(batch).await?;
        }
        Ok(removed)
    }

    /// Return the occupied first-four-byte hash partitions for committed rows.
    ///
    /// The bounded prefix set lets bucket GC avoid issuing one empty SlateDB
    /// scan for every possible partition while retaining a deterministic,
    /// exact sweep of every occupied hash range.
    pub(crate) async fn committed_hash_prefixes(&self) -> Result<HashSet<[u8; 4]>> {
        let mut rows = self.db.scan_prefix(&[PREFIX_COMMITTED]).await?;
        let mut prefixes = HashSet::new();
        while let Some(row) = rows.next().await.map_err(|source| {
            CrabError::from(crate::core::error::MetaDbError::Read {
                db: DB_LABEL.to_owned(),
                prefix: String::from("<committed-file-prefixes>"),
                source,
            })
        })? {
            let (file_hash, _) = decode_committed_file_key(&row.key)
                .map_err(|error| super::map_value_codec_error(error, DB_LABEL, &row.key))?;
            let bytes: [u8; 32] = file_hash.into();
            prefixes.insert([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        Ok(prefixes)
    }
}

/// Decode a raw SlateDB value as a 32-byte shard hash.
///
/// `key` is consumed only for the corruption-error payload; the decode
/// itself is length-checked.
#[cfg(test)]
fn decode_legacy_value(
    key: &[u8; crab_metadata::key_codec::CONTENT_KEY_LEN],
    raw: Option<&[u8]>,
) -> Result<Option<MerkleHash>> {
    match raw {
        None => Ok(None),
        Some(bytes) => crab_metadata::value_codec::decode_file_index_value(bytes)
            .map(Some)
            .map_err(|e| super::map_value_codec_error(e, DB_LABEL, key)),
    }
}

#[cfg(test)]
#[path = "file_index_tests.rs"]
mod tests;
