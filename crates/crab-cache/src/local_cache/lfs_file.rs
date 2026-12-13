use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use super::*;
use crate::catalog::ReservedFile;

/// Captured LFS cache bytes whose integrity must be checked by the LFS reader.
///
/// Keep this owner alive through verification and delivery. Release any retained
/// reader descriptors before finishing so cleanup measures reclaimable bytes.
pub struct LfsCacheFile {
    entry: PayloadRead,
    file: std::fs::File,
    path: PathBuf,
}

impl LfsCacheFile {
    /// Fingerprint the pinned cache root without revealing its path.
    pub fn root_fingerprint(&self) -> Result<[u8; 32]> {
        self.entry.root_fingerprint()
    }

    /// Open another reader of the captured object, without resolving its pathname.
    pub fn reader(&self) -> std::io::Result<std::fs::File> {
        self.file.try_clone()
    }

    /// Source key for caller-owned verification proofs.
    #[must_use]
    pub fn key(&self) -> &Path {
        &self.path
    }

    /// Finish verified delivery, or discard exactly the failed captured object.
    pub async fn finish<E: std::fmt::Display>(
        self,
        validation: std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let Self { entry, file, .. } = self;
        drop(file);
        let ((), entry) = entry.finish(validation).await?;
        entry.touch().await;
        Ok(())
    }
}

/// Journaled, bounded-memory publication of a complete SHA-256 LFS object.
pub struct LfsCacheFill {
    cache: Arc<LocalCache>,
    // Release the writer before its journal owner; Windows can defer unlink
    // until that final file handle closes.
    writer: tokio::fs::File,
    pending: ReservedFile,
    hash: Sha256,
    oid: [u8; 32],
    expected_len: u64,
    written: u64,
    path: PathBuf,
}

impl LfsCacheFill {
    /// Fingerprint the same root that owns this reservation.
    pub fn root_fingerprint(&self) -> Result<[u8; 32]> {
        self.pending.root_fingerprint()
    }

    /// Drain admitted writes before releasing an unpublished fill.
    pub async fn abort(mut self) -> Result<()> {
        self.writer.flush().await?;
        Ok(())
    }

    /// Append bytes without permitting a fill beyond its reserved complete size.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let written = self
            .written
            .checked_add(bytes.len() as u64)
            .filter(|written| *written <= self.expected_len)
            .ok_or_else(|| CacheError::CorruptObject {
                path: self.path.display().to_string(),
                reason: "LFS fill exceeds its declared size".into(),
            })?;
        self.writer.write_all(bytes).await?;
        self.hash.update(bytes);
        self.written = written;
        Ok(())
    }

    /// Publish only complete bytes whose SHA-256 matches the selected identity.
    pub async fn commit(self) -> Result<()> {
        let Self {
            cache,
            pending,
            mut writer,
            hash,
            oid,
            expected_len,
            written,
            path,
        } = self;
        writer.flush().await?;
        drop(writer);
        if written != expected_len || hash.finalize().as_slice() != oid {
            return Err(CacheError::CorruptObject {
                path: path.display().to_string(),
                reason: "LFS fill does not match its declared SHA-256 and size".into(),
            });
        }
        let reservation = pending.commit().await?;
        cache
            .record_completed_file("lfs", &path, lfs_hex(&oid), expected_len, reservation)
            .await;
        Ok(())
    }
}

impl LocalCache {
    /// Capture optional cached LFS bytes under the shared private root.
    ///
    /// A size disagreement is a miss, not proof of corruption. The consumer
    /// must verify SHA-256 and every delivered range before finishing a hit.
    pub async fn open_lfs_file(
        &self,
        oid: &[u8; 32],
        expected_len: u64,
    ) -> Result<Option<LfsCacheFile>> {
        let path = self.lfs_path(oid);
        let (entry, file) = match PayloadRead::open(self.catalog.root(), &path).await {
            Ok(source) => source,
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if file.metadata().await?.len() != expected_len {
            return Ok(None);
        }
        Ok(Some(LfsCacheFile {
            entry,
            file: file.into_std().await,
            path,
        }))
    }

    /// Reserve complete LFS retention under caller and persisted root budgets.
    ///
    /// A declined reservation returns None; cancellation drops its exact private
    /// temporary through the shared journal, without publishing partial bytes.
    pub async fn begin_lfs_fill(
        self: &Arc<Self>,
        oid: &[u8; 32],
        expected_len: u64,
    ) -> Result<Option<LfsCacheFill>> {
        let path = self.lfs_path(oid);
        let Some(reservation) = self.catalog.reserve(&path, expected_len).await? else {
            return Ok(None);
        };
        let pending = reservation.pending_file().await?;
        let writer = pending.file()?;
        Ok(Some(LfsCacheFill {
            cache: Arc::clone(self),
            pending,
            writer,
            hash: Sha256::new(),
            oid: *oid,
            expected_len,
            written: 0,
            path,
        }))
    }

    fn lfs_path(&self, oid: &[u8; 32]) -> PathBuf {
        let hash = lfs_hex(oid);
        self.root.join("lfs").join(&hash[..2]).join(hash)
    }
}

fn lfs_hex(oid: &[u8; 32]) -> String {
    oid.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
#[path = "lfs_file_tests.rs"]
mod tests;
