use crab_coordination::{CoordinationError, DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
use tokio_util::sync::CancellationToken;

use crate::{repository::Repository, server::Server};

pub(crate) struct LfsGcAdmission {
    _heartbeat: GcFenceHeartbeat,
    _lease: GcFenceLease,
}

impl LfsGcAdmission {
    pub(crate) async fn acquire(
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<Option<Self>, CoordinationError> {
        if server.billing.is_none() || repository.owning_organization().is_none() {
            return Ok(None);
        }
        // Provider sweeps take the matching exclusive repository lease.
        // Keep shared admission through the response body or verified upload.
        let lease = GcFenceLease::acquire_writer(
            repository.layout.store().inner(),
            repository.layout.repo_prefix(),
            DEFAULT_GC_FENCE_TTL,
        )
        .await?;
        let heartbeat = GcFenceHeartbeat::spawn(&lease, cancel.clone(), DEFAULT_GC_FENCE_TTL / 3);
        Ok(Some(Self {
            _heartbeat: heartbeat,
            _lease: lease,
        }))
    }
}
