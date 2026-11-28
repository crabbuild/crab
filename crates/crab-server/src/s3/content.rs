//! Write content and the Git representation it takes.
//!
//! As on the S3 gateway, content up to its Git blob limit that would not read
//! back as a Git LFS or Crab pointer is stored as a Git blob. Larger content,
//! and pointer-shaped bytes, become a Git LFS object with a literal
//! `.gitattributes` rule, so Git clients smudge it. A path that already holds
//! an LFS object keeps that representation when it is replaced.

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use crab_s3_gateway::protocol::{DEFAULT_GIT_BLOB_MAX_BYTES, Digester, Digests};
use crab_storage::Store;
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use s3s::{S3Error, S3Result, dto::StreamingBlob, s3_error};
use tokio::io::AsyncWriteExt;

use crate::{local_disk, repository::Repository, server::Server};

/// The largest single PUT S3 accepts.
pub(super) const MAX_PUT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const BLOB_MAX_BYTES: usize = DEFAULT_GIT_BLOB_MAX_BYTES as usize;

/// The verified content of one write.
pub(super) struct Content {
    pub(super) size: u64,
    pub(super) sha256: [u8; 32],
    source: Source,
}

enum Source {
    /// Content within the Git blob limit.
    Memory(Bytes),
    /// A larger request body, spooled to local staging.
    File {
        path: PathBuf,
        _staging: local_disk::StagingDirectory,
    },
    /// Completed multipart parts in object storage, in order. The store is
    /// boxed so every other source stays small.
    Parts {
        store: Box<Store>,
        paths: Vec<ObjectPath>,
    },
    /// Content already stored as the repository's Git LFS object.
    Lfs,
}

/// How a write stores its content.
pub(super) enum Representation {
    Blob(Bytes),
    /// A Git LFS object; `track` adds a literal `.gitattributes` rule.
    Lfs {
        track: bool,
    },
}

impl Content {
    /// Receives a request body with every digest S3 can verify, spilling to
    /// local staging once it outgrows a Git blob.
    pub(super) async fn receive(
        server: &Server,
        body: Option<StreamingBlob>,
        declared: Option<i64>,
        limit: u64,
    ) -> S3Result<(Self, Digests)> {
        let declared = declared
            .map(u64::try_from)
            .transpose()
            .map_err(|_| s3_error!(InvalidArgument))?;
        if declared.is_some_and(|size| size > limit) {
            return Err(too_large(limit));
        }
        let mut digester = Digester::new();
        let mut memory = Vec::new();
        let mut spool: Option<Spool> = None;
        if let Some(mut body) = body {
            while let Some(chunk) = tokio::time::timeout(BODY_IDLE_TIMEOUT, body.next())
                .await
                .map_err(|_| s3_error!(RequestTimeout))?
            {
                // s3s reports payload signature and hash failures as S3 errors.
                let chunk = chunk.map_err(|error| match error.downcast::<S3Error>() {
                    Ok(error) => *error,
                    Err(_) => s3_error!(IncompleteBody),
                })?;
                if digester.size().saturating_add(chunk.len() as u64) > limit {
                    return Err(too_large(limit));
                }
                digester.update(&chunk);
                if let Some(spool) = &mut spool {
                    spool.write(&chunk).await?;
                } else if memory.len() + chunk.len() <= BLOB_MAX_BYTES {
                    memory.extend_from_slice(&chunk);
                } else {
                    let mut started = Spool::create(server, declared.unwrap_or(limit)).await?;
                    started.write(&memory).await?;
                    started.write(&chunk).await?;
                    memory = Vec::new();
                    spool = Some(started);
                }
            }
        }
        let (size, digests) = digester.finish();
        if declared.is_some_and(|declared| declared != size) {
            return Err(s3_error!(IncompleteBody));
        }
        let source = match spool {
            Some(spool) => spool.finish().await?,
            None => Source::Memory(Bytes::from(memory)),
        };
        let content = Self {
            size,
            sha256: digests.sha256,
            source,
        };
        Ok((content, digests))
    }

    /// Hashes completed multipart parts in order, keeping content within the
    /// Git blob limit in memory.
    pub(super) async fn parts(
        store: Store,
        paths: Vec<ObjectPath>,
        size: u64,
    ) -> S3Result<(Self, Digests)> {
        let mut digester = Digester::new();
        let mut memory = (size <= BLOB_MAX_BYTES as u64).then(Vec::new);
        let mut stream = std::pin::pin!(part_stream(store.clone(), paths.clone()));
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| s3_error!(InternalError, "A part could not be read"))?;
            digester.update(&chunk);
            if let Some(memory) = &mut memory {
                memory.extend_from_slice(&chunk);
            }
        }
        let (read, digests) = digester.finish();
        if read != size {
            return Err(s3_error!(InvalidPart));
        }
        let source = match memory {
            Some(memory) => Source::Memory(Bytes::from(memory)),
            None => Source::Parts {
                store: Box::new(store),
                paths,
            },
        };
        let content = Self {
            size,
            sha256: digests.sha256,
            source,
        };
        Ok((content, digests))
    }

    /// The representation this content takes at a path, given what the path
    /// holds now.
    pub(super) fn representation(&self, replaces_lfs: bool) -> Representation {
        if replaces_lfs {
            return Representation::Lfs { track: false };
        }
        match &self.source {
            Source::Memory(bytes)
                if matches!(
                    crab_git::classify(bytes),
                    crab_git::PointerKind::NotAPointer
                ) =>
            {
                Representation::Blob(bytes.clone())
            }
            // Bytes shaped like a pointer would read back as its target, so
            // they are stored as verified LFS data instead.
            _ => Representation::Lfs { track: true },
        }
    }

    /// The Git LFS pointer naming this content.
    pub(super) fn lfs_pointer(&self) -> Vec<u8> {
        crab_git::LfsPointer {
            oid: self.sha256,
            size: self.size,
            extensions: Vec::new(),
        }
        .serialize()
    }

    /// Uploads content that is Git LFS data whatever its key holds and drops
    /// the local copy. Publication reserves local staging of its own, so a
    /// staged body must not outlive this point.
    pub(super) async fn upload_if_lfs(&mut self, repository: &Repository) -> S3Result<()> {
        if matches!(self.representation(false), Representation::Blob(_)) {
            return Ok(());
        }
        self.upload_lfs(repository).await?;
        self.source = Source::Lfs;
        Ok(())
    }

    /// Uploads this content as the repository's Git LFS object. The object is
    /// content-addressed and precedes its pointer's publication; Crab's GC
    /// grace period protects it until then and collects it if none follows.
    pub(super) async fn upload_lfs(&self, repository: &Repository) -> S3Result<()> {
        if matches!(self.source, Source::Lfs) {
            return Ok(());
        }
        crate::git::lfs::validate_size(self.size, &repository.store)
            .map_err(|_| too_large(self.size))?;
        let store =
            crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix);
        let uploaded = match &self.source {
            Source::Memory(bytes) => {
                let bytes = bytes.clone();
                store
                    .put_byte_stream_with_size(
                        &self.sha256,
                        self.size,
                        futures_util::stream::once(async move { Ok(bytes) }),
                    )
                    .await
            }
            Source::File { path, .. } => {
                store
                    .put_stream_with_size(&self.sha256, Some(self.size), path)
                    .await
            }
            Source::Parts {
                store: source,
                paths,
            } => {
                let parts = part_stream(Store::clone(source), paths.clone()).map_err(|error| {
                    crab_lfs::LfsError::Io {
                        source: std::io::Error::other(error),
                    }
                });
                store
                    .put_byte_stream_with_size(&self.sha256, self.size, parts)
                    .await
            }
            Source::Lfs => Ok(()),
        };
        uploaded.map_err(|error| {
            tracing::error!(error = ?error, "S3 LFS object upload failed");
            s3_error!(InternalError, "The object could not be stored")
        })
    }

    /// Stores this content as one object, such as a multipart part.
    pub(super) async fn store(
        &self,
        store: &Store,
        path: &ObjectPath,
        digests: &Digests,
        part_size: usize,
    ) -> S3Result<()> {
        let stored = match &self.source {
            Source::Memory(bytes) => store.put_exact(path, bytes.clone()).await,
            Source::File { path: file, .. } => {
                store
                    .put_multipart_file_retry(
                        path,
                        file,
                        self.size,
                        digests.blake3,
                        part_size,
                        &tokio_util::sync::CancellationToken::new(),
                        None,
                    )
                    .await
            }
            Source::Parts { .. } | Source::Lfs => {
                return Err(s3_error!(InternalError, "Stored content cannot be a part"));
            }
        };
        stored.map_err(|error| {
            tracing::error!(error = ?error, "S3 part storage failed");
            s3_error!(ServiceUnavailable, "The part could not be stored")
        })
    }
}

/// The bytes of multipart parts, one after another.
fn part_stream(
    store: Store,
    paths: Vec<ObjectPath>,
) -> impl futures_util::Stream<Item = Result<Bytes, crab_storage::StorageError>> + Send + 'static {
    futures_util::stream::iter(paths)
        .then(move |path| {
            let store = store.clone();
            async move { store.get_stream(&path, None).await }
        })
        .map_ok(|(_, _, stream)| stream)
        .try_flatten()
}

/// A request body spilled to local staging.
struct Spool {
    staging: local_disk::StagingDirectory,
    path: PathBuf,
    file: tokio::io::BufWriter<tokio::fs::File>,
}

impl Spool {
    async fn create(server: &Server, bytes: u64) -> S3Result<Self> {
        let staging = server
            .local_staging
            .create(bytes, &server.cancellation)
            .await
            .map_err(|error| match error {
                local_disk::Error::TooLarge => too_large(bytes),
                local_disk::Error::Busy(_) => super::busy(),
                _ => s3_error!(InternalError, "Upload staging is unavailable"),
            })?;
        let path = staging.path().join("content");
        let file = tokio::fs::File::create(&path).await.map_err(io_error)?;
        Ok(Self {
            staging,
            path,
            file: tokio::io::BufWriter::new(file),
        })
    }

    async fn write(&mut self, bytes: &[u8]) -> S3Result<()> {
        self.file.write_all(bytes).await.map_err(io_error)
    }

    async fn finish(mut self) -> S3Result<Source> {
        self.file.flush().await.map_err(io_error)?;
        Ok(Source::File {
            path: self.path,
            _staging: self.staging,
        })
    }
}

fn io_error(error: std::io::Error) -> S3Error {
    tracing::error!(%error, "S3 upload staging failed");
    s3_error!(InternalError, "Upload staging failed")
}

pub(super) fn too_large(limit: u64) -> S3Error {
    S3Error::with_message(
        s3s::S3ErrorCode::EntityTooLarge,
        format!("The object exceeds this server's {limit}-byte limit for the operation"),
    )
}
