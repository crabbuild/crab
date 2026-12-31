//! Write content and the Git representation it takes.
//!
//! As on the S3 gateway, content up to its Git blob limit that would not read
//! back as a Git LFS or Crab pointer is stored as a Git blob. Larger content,
//! and pointer-shaped bytes, become a Git LFS object with a literal
//! `.gitattributes` rule, so Git clients smudge it. A path that already holds
//! an LFS object keeps that representation when it is replaced, and a path
//! that holds a Crab file stays a Crab file: the content is chunked into Xet
//! artifacts that upload with the commit.

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use crab_s3_gateway::protocol::{DEFAULT_GIT_BLOB_MAX_BYTES, Digester, Digests};
use crab_storage::{StorageError, Store};
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use s3s::{S3Error, S3Result, dto::StreamingBlob, s3_error};
use tokio::io::AsyncWriteExt;

use crate::{local_disk, repository::Repository, server::Server};

/// The largest single PUT S3 accepts.
pub(super) const MAX_PUT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const BLOB_MAX_BYTES: usize = DEFAULT_GIT_BLOB_MAX_BYTES as usize;
/// Staging for Xet framing, shards, and the chunker's recipe store.
const XET_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;

/// The verified content of one write.
pub(super) struct Content {
    pub(super) size: u64,
    pub(super) sha256: [u8; 32],
    source: Source,
    /// Xet artifacts, once the key turns out to hold a Crab file.
    xet: Option<Xet>,
    pub(super) upload: Option<crate::billing::uploads::Upload>,
}

/// Content chunked into native Crab artifacts in local staging, which must
/// outlive the publication that uploads them.
struct Xet {
    pointer: Vec<u8>,
    content: crab_remote::prepare::PreparedContent,
    _staging: local_disk::StagingDirectory,
}

/// What a key holds before a write replaces it.
#[derive(Clone, Copy)]
pub(super) enum Held {
    Lfs,
    Crab,
    Other,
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
}

/// How a write stores its content.
pub(super) enum Representation {
    Blob(Bytes),
    /// A Git LFS object; `track` adds a literal `.gitattributes` rule.
    Lfs {
        track: bool,
    },
    /// A Crab pointer whose Xet artifacts upload with the commit.
    Crab(Vec<u8>),
}

impl Content {
    /// Receives a request body with every digest S3 can verify, spilling to
    /// local staging once it outgrows a Git blob.
    pub(super) async fn receive(
        server: &Server,
        repository: &Repository,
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
        let reserved = declared.unwrap_or(limit);
        let upload = server
            .reserve_upload(repository, reserved)
            .await
            .map_err(|error| staging_error(error, reserved))?;
        // PyArrow can upload multiple parts concurrently without a length.
        // Keep the upload quota at the maximum, but grow disk reservations
        // in MiB increments so small parts can share the staging budget.
        let staging_bytes = |size: u64| {
            declared.unwrap_or_else(|| size.next_multiple_of(DEFAULT_GIT_BLOB_MAX_BYTES).min(limit))
        };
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
                let next = digester.size().saturating_add(chunk.len() as u64);
                if next > reserved && declared.is_some() {
                    return Err(s3_error!(IncompleteBody));
                }
                if next > limit {
                    return Err(too_large(limit));
                }
                digester.update(&chunk);
                if let Some(spool) = &mut spool {
                    if next > spool.staging.reservation().bytes() {
                        let bytes = staging_bytes(next);
                        server
                            .local_staging
                            .resize(spool.staging.reservation(), bytes)
                            .map_err(|error| staging_error(error, bytes))?;
                    }
                    spool.write(&chunk).await?;
                } else if memory.len() + chunk.len() <= BLOB_MAX_BYTES {
                    memory.extend_from_slice(&chunk);
                } else {
                    let mut started = Spool::create(server, staging_bytes(next)).await?;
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
            xet: None,
            upload,
        };
        Ok((content, digests))
    }

    /// Hashes completed multipart parts in order, keeping content within the
    /// Git blob limit in memory.
    pub(super) async fn parts(
        server: &Server,
        repository: &Repository,
        store: Store,
        paths: Vec<ObjectPath>,
        size: u64,
    ) -> S3Result<(Self, Digests)> {
        let mut digester = Digester::new();
        let upload = server
            .reserve_upload(repository, size)
            .await
            .map_err(|error| staging_error(error, size))?;
        let mut memory = (size <= BLOB_MAX_BYTES as u64).then(Vec::new);
        let mut stream = std::pin::pin!(part_stream(store.clone(), paths.clone()));
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| s3_error!(InternalError, "A part could not be read"))?;
            if digester.size().saturating_add(chunk.len() as u64) > size {
                return Err(s3_error!(InvalidPart));
            }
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
            xet: None,
            upload,
        };
        Ok((content, digests))
    }

    /// The representation this content takes at a key, given what the key
    /// holds now, or `None` while a Crab file awaits [`Self::prepare_xet`].
    pub(super) fn representation(&self, held: Held) -> Option<Representation> {
        match held {
            Held::Crab => {
                return self
                    .xet
                    .as_ref()
                    .map(|xet| Representation::Crab(xet.pointer.clone()));
            }
            Held::Lfs => return Some(Representation::Lfs { track: false }),
            Held::Other => {}
        }
        Some(match &self.source {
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
        })
    }

    /// Chunks this content into native Crab artifacts for a key that holds a
    /// Crab file. They stay in local staging until the publication that
    /// attaches them uploads them.
    pub(super) async fn prepare_xet(&mut self, server: &Server) -> S3Result<()> {
        if self.xet.is_some() {
            return Ok(());
        }
        // Xorbs hold the content again, at most, plus framing and shards.
        let bytes = self
            .size
            .saturating_mul(2)
            .saturating_add(XET_OVERHEAD_BYTES);
        if let Some(upload) = &self.upload {
            // Include the rounded disk reservation for a chunked body.
            let body = match &self.source {
                Source::File { _staging, .. } => _staging.reservation().bytes(),
                _ => self.size,
            };
            upload
                .resize(body.saturating_add(bytes))
                .await
                .map_err(|error| staging_error(error, bytes))?;
        }
        let staging = server
            .local_staging
            .create(bytes, &server.cancellation)
            .await
            .map_err(|error| staging_error(error, bytes))?;
        let path = match &self.source {
            Source::File { path, .. } => path.clone(),
            Source::Memory(bytes) => {
                let path = staging.path().join("content");
                tokio::fs::write(&path, bytes).await.map_err(io_error)?;
                path
            }
            Source::Parts { store, paths } => {
                let path = staging.path().join("content");
                let mut file = tokio::io::BufWriter::new(
                    tokio::fs::File::create(&path).await.map_err(io_error)?,
                );
                let mut parts = std::pin::pin!(part_stream(Store::clone(store), paths.clone()));
                while let Some(chunk) = parts.next().await {
                    let chunk =
                        chunk.map_err(|_| s3_error!(InternalError, "A part could not be read"))?;
                    file.write_all(&chunk).await.map_err(io_error)?;
                }
                file.flush().await.map_err(io_error)?;
                path
            }
        };
        let sources = [crab_remote::prepare::NativeSource::Hydrated(
            crab_remote::prepare::HydratedSource {
                path,
                descriptor: None,
                size: self.size,
                expected_hash: None,
            },
        )];
        let cancel = server.cancellation.child_token();
        let (content, pointers) =
            crab_remote::prepare::prepare_native_content(&sources, staging.path(), bytes, &cancel)
                .await
                .map_err(|error| {
                    tracing::error!(error = ?error, "S3 Crab content preparation failed");
                    s3_error!(
                        InternalError,
                        "The content could not be prepared as a Crab file"
                    )
                })?;
        let pointer = pointers
            .into_iter()
            .next()
            .ok_or_else(|| s3_error!(InternalError))?;
        self.xet = Some(Xet {
            pointer,
            content,
            _staging: staging,
        });
        Ok(())
    }

    /// The Xet artifacts a publication attaches, once prepared.
    pub(super) fn xet_content(&self) -> Option<crab_remote::prepare::PreparedContent> {
        self.xet.as_ref().map(|xet| xet.content.clone())
    }

    pub(super) async fn store_table(
        self,
        server: &Server,
        repository: &Repository,
        path: &ObjectPath,
        hash: [u8; 32],
    ) -> S3Result<()> {
        let store = &repository.store;
        let source = match self.source {
            Source::Memory(bytes) => {
                let existing = match store.create_strict(path, bytes).await {
                    Ok(()) => false,
                    Err(StorageError::StateConflict { .. }) => true,
                    Err(error) => return Err(super::tables::storage_error(error)),
                };
                // A competing multipart object may be much larger than this PUT.
                let verified = store.verify_bounded(path, &hash, self.size).await;
                return match verified {
                    Err(StorageError::CorruptObject { .. }) if existing => Err(s3_error!(
                        PreconditionFailed,
                        "Table files cannot be replaced"
                    )),
                    result => result.map(|_| ()).map_err(super::tables::storage_error),
                };
            }
            Source::Parts { store, paths } => {
                let mut spool = Spool::create(server, self.size).await?;
                let mut stream = std::pin::pin!(part_stream(*store, paths));
                while let Some(chunk) = stream.next().await {
                    spool
                        .write(&chunk.map_err(super::tables::storage_error)?)
                        .await?;
                }
                spool.finish().await?
            }
            file @ Source::File { .. } => file,
        };
        let Source::File {
            path: file,
            _staging,
        } = source
        else {
            return Err(s3_error!(InternalError));
        };

        // The verified multipart upload lands outside the public keyspace.
        // Conditional promotion keeps readers and competing writers off partial bytes.
        let staged = repository
            .layout
            .table_upload_prefix()
            .join(uuid::Uuid::now_v7().simple().to_string());
        let result = async {
            store
                .put_multipart_file_retry(
                    &staged,
                    &file,
                    self.size,
                    hash,
                    16 * 1024 * 1024,
                    &server.cancellation,
                    None,
                )
                .await?;
            store
                .verify_size_and_hash(&staged, self.size, &hash)
                .await?;
            let exists = match store.copy_if_not_exists(&staged, path).await {
                Ok(()) => false,
                Err(StorageError::StateConflict { .. }) => true,
                Err(error) => return Err(error),
            };
            if exists && store.head(path).await?.size != self.size {
                return Err(StorageError::StateConflict {
                    path: path.to_string(),
                });
            }
            match store.verify_size_and_hash(path, self.size, &hash).await {
                Err(StorageError::CorruptObject { .. }) if exists => {
                    Err(StorageError::StateConflict {
                        path: path.to_string(),
                    })
                }
                result => result,
            }
        }
        .await;
        if let Err(error) = store.delete(&staged).await
            && !matches!(error, StorageError::NotFound { .. })
        {
            tracing::warn!(?error, "Table upload staging cleanup failed");
        }
        result.map_err(super::tables::storage_error)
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

    /// Uploads this content as the repository's Git LFS object. The object is
    /// content-addressed and precedes its pointer's publication.
    pub(super) async fn upload_lfs(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> S3Result<()> {
        crate::git::lfs::validate_size(self.size, &repository.store)
            .map_err(|_| too_large(self.size))?;
        let _gc_admission = crate::git::lfs::LfsGcAdmission::acquire(server, repository, cancel)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "S3 LFS upload admission deferred");
                s3_error!(
                    ServiceUnavailable,
                    "Repository LFS upload is temporarily unavailable"
                )
            })?;
        if cancel.is_cancelled() {
            return Err(s3_error!(RequestTimeout));
        }
        if let Some(billing) = &server.billing
            && repository.owning_organization().is_some()
        {
            // The S3 representation publishes its ref after this upload.
            billing
                .protect_lfs_uploads(repository, &[(self.sha256, self.size)])
                .await
                .map_err(|error| {
                    if matches!(error, crate::billing::Error::StorageLimit) {
                        return s3_error!(AccessDenied, "Organization storage limit exceeded");
                    }
                    tracing::warn!(%error, "S3 LFS upload protection unavailable");
                    s3_error!(
                        ServiceUnavailable,
                        "Repository LFS upload is temporarily unavailable"
                    )
                })?;
        }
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
        };
        uploaded.map_err(|error| {
            tracing::error!(error = ?error, "S3 LFS object upload failed");
            s3_error!(InternalError, "The object could not be stored")
        })?;
        Ok(())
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
            Source::Parts { .. } => {
                return Err(s3_error!(InternalError, "Parts cannot be stored again"));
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
            .map_err(|error| staging_error(error, bytes))?;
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

fn staging_error(error: local_disk::Error, bytes: u64) -> S3Error {
    match error {
        local_disk::Error::TooLarge => too_large(bytes),
        local_disk::Error::Busy(_) => super::busy(),
        _ => s3_error!(InternalError, "Upload staging is unavailable"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::http::Harness;

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_chunked_parts_share_staging_and_grow_before_spilling() {
        let h = Harness::with_ci_key("s3-chunked-parts").await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let receive = |byte: u8| {
            let chunk = Bytes::from(vec![byte; BLOB_MAX_BYTES / 2]);
            let body = StreamingBlob::wrap(futures_util::stream::iter(
                (0..9).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
            ));
            Content::receive(&h.server, &repo, Some(body), None, MAX_PUT_BYTES)
        };
        // Hold both files until both streams finish, as two in-flight parts
        // would. Two maximum PUT reservations exceed the test server's 8 GiB.
        let ((a, _), (b, _)) = tokio::try_join!(receive(1), receive(2)).unwrap();
        for (content, byte) in [(a, 1), (b, 2)] {
            let Source::File { path, _staging } = content.source else {
                panic!("large part stayed in memory");
            };
            assert_eq!(
                _staging.reservation().bytes(),
                5 * DEFAULT_GIT_BLOB_MAX_BYTES
            );
            let bytes = tokio::fs::read(path).await.unwrap();
            assert_eq!(bytes.len(), 9 * BLOB_MAX_BYTES / 2);
            assert!(bytes.iter().all(|&value| value == byte));
        }
        h.close().await;
    }
}
