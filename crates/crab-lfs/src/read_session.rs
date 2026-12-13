use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

#[cfg(test)]
use super::read_cache::MAX_LOCAL_FILES;
use super::read_cache::{LOCAL_BLOCK_BYTES, LfsReadCache};

// The full SHA-256 authenticates these block proofs. Subsequent reads verify
// copied bytes against them, never file timestamps or a reusable pathname.
pub(super) struct VerifiedLocal {
    file: Option<File>,
    blocks: Vec<blake3::Hash>,
}

/// Tracks verification jobs whose read futures can be cancelled independently.
///
/// Drop read futures/streams before closing. Close rejects further hash work and
/// waits for every admitted blocking verification job, including detached joins.
#[derive(Clone)]
pub struct LfsReadSession(Arc<State>);

struct State {
    cache: Mutex<Option<LfsReadCache>>,
    tasks: TaskTracker,
}

impl Default for LfsReadSession {
    fn default() -> Self {
        Self::new(LfsReadCache::default())
    }
}

impl LfsReadSession {
    /// Track one operation while retaining proofs in a caller-owned cache.
    ///
    /// Close each operation after dropping its read futures/streams. Drop the
    /// shared cache after all operations close to release retained local sources.
    #[must_use]
    pub fn new(cache: LfsReadCache) -> Self {
        Self(Arc::new(State {
            cache: Mutex::new(Some(cache)),
            tasks: TaskTracker::new(),
        }))
    }

    pub(crate) fn cache(&self) -> std::io::Result<LfsReadCache> {
        self.0
            .cache
            .lock()
            .map_err(|_| std::io::Error::other("LFS verification admission is unavailable"))?
            .clone()
            .ok_or_else(closed)
    }

    /// Stop verification admission and wait for already-started jobs.
    pub async fn close(&self) {
        {
            let mut cache = self
                .0
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(cache.take());
            self.0.tasks.close();
        }
        self.0.tasks.wait().await;
    }

    /// Read verified local bytes, retaining bounded block proofs and the opened source.
    ///
    /// The first read verifies complete SHA-256 and size. Later ranges verify every
    /// covered block; source replacement/unlink cannot redirect the retained file.
    /// Only open-time absence returns None. Close drains admitted work and releases
    /// this session's cache claim; a caller-owned cache can retain checked sources
    /// for later operations. Stop/drop read futures before closing.
    pub async fn read_local_range(
        &self,
        storage: &Path,
        oid: &[u8; 32],
        size: u64,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> crate::Result<Option<Bytes>> {
        let path = crate::local::object_path(storage, oid);
        self.read_range(path, None, oid, size, range, cancel).await
    }

    /// Read a captured file using whole-object and retained block verification.
    ///
    /// `key` identifies the caller's selected source in this proof cache; the
    /// descriptor supplies bytes without reopening that path. Only bounded block
    /// proofs survive this operation; keep the external cache lease until session
    /// close drains its jobs. Later reads check their newly captured descriptors.
    pub async fn read_opened_range(
        &self,
        key: &Path,
        file: File,
        oid: &[u8; 32],
        size: u64,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> crate::Result<Bytes> {
        self.read_range(key.to_owned(), Some(file), oid, size, range, cancel)
            .await?
            .ok_or_else(|| std::io::Error::other("captured LFS source is unavailable").into())
    }

    async fn read_range(
        &self,
        path: std::path::PathBuf,
        opened: Option<File>,
        oid: &[u8; 32],
        size: u64,
        range: Range<u64>,
        cancel: &CancellationToken,
    ) -> crate::Result<Option<Bytes>> {
        if range.start > range.end || range.end > size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "local LFS read range exceeds its declared size",
            )
            .into());
        }
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled().into()),
            result = crate::object_store::origin::verification_permit() => result?,
        };
        let captured = opened.is_some();
        let entry = self.cache()?.local(path.clone(), *oid, size, captured)?;
        let oid = *oid;
        let cancel = cancel.clone();
        self.spawn_blocking(move || {
            let _permit = permit;
            let mut opened = opened;
            let mut entry = entry
                .as_ref()
                .map(|entry| {
                    entry.lock().map_err(|_| {
                        std::io::Error::other("local LFS source ownership is unavailable")
                    })
                })
                .transpose()?;
            if let Some(guard) = entry.as_mut()
                && let Some(source) = guard.as_mut()
            {
                let mut bytes = range_buffer(&range)?;
                if captured {
                    source.file = opened.take();
                }
                let result = source.read_range(&oid, size, range, &cancel, &mut bytes);
                // Captured cache reads retain hashes, not handles or eviction
                // leases. Local worktree reads retain their selected source.
                if captured {
                    source.file = None;
                }
                if result.is_err() {
                    // This read fails against the selected source. A later read
                    // may freshly verify a repaired path; it never hides this error.
                    **guard = None;
                }
                result?;
                return Ok(Some(Bytes::from(bytes)));
            }
            let mut file = match opened.map(Ok).unwrap_or_else(|| File::open(path)) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            file.rewind()?;
            // Absence selects remote before allocating another range buffer.
            // Otherwise remote-only reads allocate and discard local output first.
            let mut bytes = range_buffer(&range)?;
            let mut source = VerifiedLocal::verify(
                file,
                &oid,
                size,
                range,
                &cancel,
                &mut bytes,
                entry.is_some(),
            )?;
            if captured {
                source.file = None;
            }
            if let Some(mut guard) = entry {
                *guard = Some(source);
            }
            Ok(Some(Bytes::from(bytes)))
        })?
        .await
        .map_err(std::io::Error::other)?
    }

    pub(crate) fn spawn_blocking<F, T>(&self, job: F) -> std::io::Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let state = self
            .0
            .cache
            .lock()
            .map_err(|_| std::io::Error::other("LFS verification admission is unavailable"))?;
        if state.is_none() {
            return Err(closed());
        }
        Ok(self.0.tasks.spawn_blocking(job))
    }
}

impl VerifiedLocal {
    fn verify(
        mut file: File,
        oid: &[u8; 32],
        size: u64,
        range: Range<u64>,
        cancel: &CancellationToken,
        output: &mut Vec<u8>,
        retain: bool,
    ) -> crate::Result<Self> {
        if file.metadata()?.len() != size {
            return Err(corrupt(oid));
        }
        let mut blocks = Vec::new();
        if retain {
            blocks
                .try_reserve_exact(size.div_ceil(LOCAL_BLOCK_BYTES as u64) as usize)
                .map_err(|source| std::io::Error::new(std::io::ErrorKind::OutOfMemory, source))?;
        }
        let mut sha256 = Sha256::new();
        let mut buffer = vec![0; LOCAL_BLOCK_BYTES];
        let mut offset = 0;
        while offset < size {
            let length = (size - offset).min(LOCAL_BLOCK_BYTES as u64) as usize;
            read_block(&mut file, &mut buffer[..length], oid, cancel)?;
            sha256.update(&buffer[..length]);
            if retain {
                blocks.push(blake3::hash(&buffer[..length]));
            }
            copy_selected(&buffer[..length], offset, &range, output);
            offset += length as u64;
        }
        if file.read(&mut [0; 1])? != 0 || sha256.finalize().as_slice() != oid {
            return Err(corrupt(oid));
        }
        Ok(Self {
            file: Some(file),
            blocks,
        })
    }

    fn read_range(
        &mut self,
        oid: &[u8; 32],
        size: u64,
        range: Range<u64>,
        cancel: &CancellationToken,
        output: &mut Vec<u8>,
    ) -> crate::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("LFS source is not captured"))?;
        if file.metadata()?.len() != size {
            return Err(corrupt(oid));
        }
        let first = range.start / LOCAL_BLOCK_BYTES as u64;
        let end = range.end.div_ceil(LOCAL_BLOCK_BYTES as u64);
        let mut buffer = vec![0; LOCAL_BLOCK_BYTES];
        file.seek(SeekFrom::Start(first * LOCAL_BLOCK_BYTES as u64))?;
        for index in first..end {
            let offset = index * LOCAL_BLOCK_BYTES as u64;
            let length = (size - offset).min(LOCAL_BLOCK_BYTES as u64) as usize;
            read_block(file, &mut buffer[..length], oid, cancel)?;
            if self.blocks.get(index as usize) != Some(&blake3::hash(&buffer[..length])) {
                return Err(corrupt(oid));
            }
            copy_selected(&buffer[..length], offset, &range, output);
        }
        Ok(())
    }
}

fn read_block(
    file: &mut File,
    bytes: &mut [u8],
    oid: &[u8; 32],
    cancel: &CancellationToken,
) -> crate::Result<()> {
    if cancel.is_cancelled() {
        return Err(cancelled().into());
    }
    file.read_exact(bytes).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            corrupt(oid)
        } else {
            error.into()
        }
    })
}

fn range_buffer(range: &Range<u64>) -> crate::Result<Vec<u8>> {
    let capacity = usize::try_from(range.end - range.start).map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|source| std::io::Error::new(std::io::ErrorKind::OutOfMemory, source))?;
    Ok(bytes)
}

fn copy_selected(block: &[u8], offset: u64, range: &Range<u64>, output: &mut Vec<u8>) {
    let start = range.start.max(offset);
    let end = range.end.min(offset + block.len() as u64);
    if start < end {
        output.extend_from_slice(&block[(start - offset) as usize..(end - offset) as usize]);
    }
}

fn corrupt(oid: &[u8; 32]) -> crate::LfsError {
    crate::LfsError::ObjectCorrupt {
        oid: crab_git::lfs_pointer::hex_encode(oid),
    }
}

fn closed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "LFS read session is closed")
}

fn cancelled() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "local LFS verification cancelled",
    )
}

#[cfg(test)]
#[path = "read_session_tests.rs"]
mod tests;
