use std::ops::Range;

use crab_read::ProjectedArtifact;
use crab_remote_git::BlobMetadata;
use futures_util::FutureExt as _;
use tokio::sync::OnceCell;

use super::*;
use crate::api::{
    artifact_content::{ProjectedRead, ProjectionOpenError, ProjectionReuse},
    dataset_timing::{Phase, ReadTiming},
};

const MAX_INLINE: u64 = 1024 * 1024;

pub(in crate::api::datasets) struct Source {
    pub(in crate::api::datasets) metadata: BlobMetadata,
    pub(in crate::api::datasets) size: u64,
    inline: Option<Bytes>,
    lfs_oid: Option<[u8; 32]>,
    ranges: Option<crab_lfs::object_store::VerifiedRanges>,
    projected: Option<ProjectedArtifact>,
}

impl Source {
    pub(in crate::api::datasets) async fn resolve(
        data: &Dataset,
        path: &str,
    ) -> Result<Self, Problem> {
        Self::bounded(data, path, MAX_INLINE, 12).await
    }

    // Prepared native splits already passed the Git blob admission limit.
    // Inventory reads retain their smaller inline shard bound.
    pub(in crate::api::datasets) async fn prepared(
        data: &Dataset,
        path: &str,
    ) -> Result<Self, Problem> {
        Self::bounded(data, path, crate::server::MAX_BLOB_BYTES, 12).await
    }

    pub(in crate::api::datasets) async fn open(
        data: &Dataset,
        path: &str,
    ) -> Result<Self, Problem> {
        Self::bounded(data, path, MAX_INLINE, 1).await
    }

    async fn bounded(
        data: &Dataset,
        path: &str,
        limit: u64,
        minimum: u64,
    ) -> Result<Self, Problem> {
        let path = dataset_path(path)?;
        let metadata = data.snapshot.blob_metadata(&path, &data.operation).await?;
        let size = metadata
            .logical_size
            .filter(|size| metadata.kind == EntryKind::Blob && *size >= minimum)
            .ok_or(Error::Input("Dataset sources must be regular files"))?;
        match metadata.classification {
            ContentClassification::OrdinaryGit if size <= limit => {}
            ContentClassification::CrabPointer | ContentClassification::LfsPointer => {}
            _ => {
                return Err(Error::Input(
                    "Large dataset files require native Crab storage or Git LFS",
                )
                .into());
            }
        }
        Ok(Self {
            metadata,
            size,
            inline: None,
            lfs_oid: None,
            ranges: None,
            projected: None,
        })
    }

    // Preparing the footer already loads a small Git blob or the LFS
    // pointer. Never hydrate a native Crab object to derive a download tag.
    pub(super) fn download_hash(&self) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        self.lfs_oid
            .or_else(|| self.inline.as_ref().map(|blob| Sha256::digest(blob).into()))
    }

    pub(in crate::api::datasets) async fn read(
        &mut self,
        context: &Reader<'_>,
        range: Range<u64>,
    ) -> Result<Bytes, Problem> {
        let size = self.size;
        let length = range
            .end
            .checked_sub(range.start)
            .filter(|length| *length > 0 && range.end <= size)
            .and_then(|length| usize::try_from(length).ok())
            .ok_or(Error::Invalid)?;
        if self.metadata.classification == ContentClassification::OrdinaryGit {
            if self.inline.is_none() {
                let object = Phase::Range
                    .measure(
                        context.timing,
                        context.data.operation.read_object(self.metadata.oid),
                    )
                    .await?;
                if object.data.len() as u64 != size {
                    return Err(Error::Invalid.into());
                }
                self.inline = Some(object.data);
            }
            let blob = self.inline.as_ref().ok_or(Error::Invalid)?;
            return Ok(blob.slice(range.start as usize..range.end as usize));
        }

        if self.metadata.classification == ContentClassification::LfsPointer {
            return Phase::Range
                .measure(context.timing, self.lfs_range(context, range))
                .await;
        }

        if self.projected.is_none() {
            let blob = Phase::Pointer
                .measure(
                    context.timing,
                    context.data.operation.read_object(self.metadata.oid),
                )
                .await?;
            let pointer = crab_read::ArtifactPointer::parse(&blob.data).map_err(ApiError::from)?;
            if pointer.size() != size {
                return Err(Error::Invalid.into());
            }
            Phase::Grant
                .measure(
                    context.timing,
                    app::membership(context.server, context.principal, context.repo),
                )
                .await?;
            let session = context.projection().await?;
            let projected = Phase::Pointer
                .measure(context.timing, session.bind(pointer))
                .await
                .map_err(ApiError::from)?;
            self.projected = Some(projected);
        }
        let projected = self.projected.as_ref().ok_or(Error::Invalid)?;
        let session = context.projection().await?;
        let bytes = Phase::Range
            .measure(
                context.timing,
                session.read(context.server, projected, range, length),
            )
            .await
            .map_err(ApiError::from)?;
        Ok(bytes)
    }

    async fn lfs_range(
        &mut self,
        context: &Reader<'_>,
        range: Range<u64>,
    ) -> Result<Bytes, Problem> {
        use crate::git::lfs;
        let repo = context.repo;
        let oid = if let Some(oid) = self.lfs_oid {
            oid
        } else {
            let blob = context
                .data
                .operation
                .read_object(self.metadata.oid)
                .await?;
            let pointer = crab_git::LfsPointer::parse(&blob.data)
                .map_err(lfs::Error::from)
                .map_err(Error::from)?;
            lfs::validate_size(pointer.size, &repo.store).map_err(Error::from)?;
            if pointer.size != self.size {
                return Err(Error::Invalid.into());
            }
            self.lfs_oid = Some(pointer.oid);
            pointer.oid
        };
        let cache = &context.server.dataset_indexes.sharded;
        let key = store::CacheKey::Lfs(oid, self.size, range.clone());
        let interactive = context.admission.is_some();
        let fetch = async {
            if self.ranges.is_none() {
                // Interactive pages check the grant before querying and before
                // returning. Only a reader opening a new origin stream needs
                // this additional check, including a waiter retrying a miss.
                app::membership(context.server, context.principal, repo).await?;
                let metrics = context.server.metrics.datasets();
                let source = if interactive {
                    &metrics.page
                } else {
                    &metrics.prepare
                };
                let lfs =
                    crab_lfs::LfsObjectStore::new(source.observe(&repo.store), &repo.config.prefix);
                let mut ranges = lfs
                    .verified_ranges(&oid, self.size)
                    .await
                    .map_err(Error::from)?;
                // Only a background worker may perform a full hash to establish a missing
                // proof. Interactive reads must never silently download the entire shard.
                if ranges.is_none() && !interactive {
                    lfs.verify_size(&oid, self.size)
                        .await
                        .map_err(Error::from)?;
                    ranges = lfs
                        .verified_ranges(&oid, self.size)
                        .await
                        .map_err(Error::from)?;
                }
                self.ranges = ranges;
            }
            let verified = self.ranges.as_ref().ok_or(Error::Invalid)?;
            Ok::<_, Problem>(verified.read(range).await.map_err(Error::from)?)
        };
        if interactive {
            cache.load(repo, key, fetch).await
        } else {
            fetch.await
        }
    }
}

pub(in crate::api::datasets) struct Reader<'a> {
    pub(in crate::api::datasets) server: &'a Server,
    pub(in crate::api::datasets) principal: &'a Principal,
    pub(in crate::api::datasets) repo: &'a Repository,
    pub(in crate::api::datasets) data: &'a Dataset,
    pub(in crate::api::datasets) cancel: &'a CancellationToken,
    pub(in crate::api::datasets) timing: Option<&'a ReadTiming>,
    admission: Option<&'a rows::PageAdmission<'a>>,
    native: OnceCell<ProjectedRead>,
    reuse: &'a ProjectionReuse,
}

impl<'a> Reader<'a> {
    pub(in crate::api::datasets) fn new(
        server: &'a Server,
        principal: &'a Principal,
        repo: &'a Repository,
        data: &'a Dataset,
        cancel: &'a CancellationToken,
        reuse: &'a ProjectionReuse,
        admission: Option<&'a rows::PageAdmission<'a>>,
    ) -> Self {
        Self {
            server,
            principal,
            repo,
            data,
            cancel,
            timing: admission.map(|admission| admission.timing),
            admission,
            native: OnceCell::new(),
            reuse,
        }
    }

    async fn projection(&self) -> Result<&ProjectedRead, Problem> {
        self.native
            .get_or_try_init(|| async {
                // Every native page enters projection admission without an
                // active page slot. Acquiring in the opposite order can
                // strand pages waiting on each other's permits.
                if let Some(admission) = self.admission {
                    admission.release().await;
                }
                let read = ProjectedRead::open(
                    self.server,
                    self.repo,
                    self.cancel,
                    self.reuse,
                    &self.data.state_digest,
                    self.timing,
                )
                .boxed()
                .await
                .map_err(|error| match error {
                    ProjectionOpenError::Busy => Problem::Content(StatusCode::TOO_MANY_REQUESTS),
                    ProjectionOpenError::Content(error) => (*error).into(),
                })?;
                if let Some(admission) = self.admission {
                    admission.acquire(self.server).await?;
                }
                Ok(read)
            })
            .await
    }
}
