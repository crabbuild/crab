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

pub(super) struct Source {
    pub(super) metadata: BlobMetadata,
    pub(super) size: u64,
    inline: Option<Bytes>,
    projected: Option<ProjectedArtifact>,
}

impl Source {
    pub(super) async fn resolve(data: &Dataset, path: &str) -> Result<Self, Problem> {
        let path = dataset_path(path)?;
        let metadata = data.snapshot.blob_metadata(&path, &data.operation).await?;
        let size = metadata
            .logical_size
            .filter(|size| metadata.kind == EntryKind::Blob && *size >= 12)
            .ok_or(Error::Input("Parquet shards must be regular files"))?;
        match metadata.classification {
            ContentClassification::OrdinaryGit if size <= MAX_INLINE => {}
            ContentClassification::CrabPointer => {}
            _ => {
                return Err(
                    Error::Input("Large Parquet shards require native Crab storage").into(),
                );
            }
        }
        Ok(Self {
            metadata,
            size,
            inline: None,
            projected: None,
        })
    }

    pub(super) async fn read(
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
