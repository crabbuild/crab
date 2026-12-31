use super::write;
use crate::cells::{
    Address, CellClient,
    billing::{
        ConfigureUploads, Inspect, Release, Reserve, Resize, Ticket,
        custody::{Outstanding, Recover},
    },
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use super::{Billing, Error};

mod multipart;
use crate::{local_disk, repository::Repository, server::Server};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    pub(crate) max_concurrent: i32,
    pub(crate) staging_bytes: i64,
}

#[derive(Serialize)]
pub(crate) struct Status {
    #[serde(flatten)]
    limits: Limits,
    pub(crate) active: i64,
    pub(crate) reserved_bytes: i64,
    pub(crate) stored_part_bytes: i64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Pending {
    pub(crate) worker: Uuid,
    pub(crate) attempt: Uuid,
    pub(crate) repository: Uuid,
    pub(crate) started_at: i64,
    pub(crate) reserved_bytes: i64,
    pub(crate) multipart: Option<Uuid>,
    pub(crate) part_key: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    pub(crate) worker: Uuid,
    pub(crate) attempt: Uuid,
    pub(crate) reserved_bytes: i64,
    pub(crate) multipart: Option<Uuid>,
    pub(crate) audit_digest: String,
}

impl Billing {
    pub(crate) async fn pending_upload(
        &self,
        payer: Uuid,
        worker: Option<Uuid>,
    ) -> Result<Option<Pending>, Error> {
        Ok(self
            .cells
            .query::<Outstanding>(Address::Billing, None, (payer, worker))
            .await?
            .output)
    }

    pub(crate) async fn recover_upload(
        &self,
        payer: Uuid,
        review: Review,
    ) -> Result<Review, Error> {
        let worker = review.worker;
        if worker == self.worker || !super::storage_coverage::valid_digest(&review.audit_digest) {
            return Err(Error::Conflict);
        }
        if !write::<Recover>(&self.cells, (payer, review.clone()))
            .await?
            .output
        {
            return Err(Error::Conflict);
        }
        Ok(review)
    }

    pub(crate) async fn upload_limits(&self, payer: Uuid) -> Result<Option<Status>, Error> {
        let state = self
            .cells
            .query::<Inspect>(Address::Billing, None, payer)
            .await?
            .output;
        let (Some(slots), Some(staging_bytes)) = (state.max_concurrent, state.staging_bytes) else {
            return Ok(None);
        };
        Ok(Some(Status {
            limits: Limits {
                max_concurrent: i32::try_from(slots).map_err(|_| Error::Reconcile)?,
                staging_bytes,
            },
            active: state.active,
            reserved_bytes: state.reserved,
            stored_part_bytes: state.stored,
        }))
    }

    pub(crate) async fn set_upload_limits(
        &self,
        payer: Uuid,
        limits: &Limits,
    ) -> Result<(), Error> {
        if self.account(payer).await?.is_none() {
            return Err(Error::Conflict);
        }
        write::<ConfigureUploads>(
            &self.cells,
            (payer, limits.max_concurrent, limits.staging_bytes),
        )
        .await?;
        tracing::info!(organization=%payer, limits.max_concurrent, limits.staging_bytes,
            "Updated managed upload limits");
        Ok(())
    }
}

pub(crate) struct Upload {
    cells: Arc<CellClient>,
    tracker: TaskTracker,
    ticket: Ticket,
}

impl Server {
    pub(crate) async fn reserve_upload(
        &self,
        repo: &Repository,
        bytes: u64,
    ) -> Result<Option<Upload>, local_disk::Error> {
        let (Some(billing), Some(payer)) = (&self.billing, repo.owning_organization()) else {
            return Ok(None);
        };
        billing
            .reserve_upload(&self.receives, payer, repo.id, bytes)
            .await
    }
}

impl Billing {
    pub(super) async fn reserve_upload(
        &self,
        tracker: &TaskTracker,
        payer: Uuid,
        repository: Uuid,
        bytes: u64,
    ) -> Result<Option<Upload>, local_disk::Error> {
        let ticket = Ticket {
            payer,
            repository,
            worker: self.worker,
            attempt: Uuid::now_v7(),
        };
        let cells = self.cells.clone();
        let releases = tracker.clone();
        let bytes = i64::try_from(bytes).map_err(|_| local_disk::Error::TooLarge)?;
        // Finish admission after a disconnect. Dropping the undelivered
        // result then schedules the same release as a normal request.
        tracker
            .spawn(async move {
                match write::<Reserve>(&cells, (ticket, bytes))
                    .await
                    .map_err(busy)?
                    .output
                {
                    Some(true) => Ok(Some(Upload {
                        cells,
                        tracker: releases,
                        ticket,
                    })),
                    Some(false) => Err(local_disk::Error::Busy(None)),
                    None => Ok(None),
                }
            })
            .await?
    }
}

fn busy(source: Error) -> local_disk::Error {
    local_disk::Error::Busy(Some(Box::new(source)))
}

impl Upload {
    pub(crate) async fn resize(&self, bytes: u64) -> Result<(), local_disk::Error> {
        let size = i64::try_from(bytes).map_err(|_| local_disk::Error::TooLarge)?;
        if !write::<Resize>(&self.cells, (self.ticket, size))
            .await
            .map_err(busy)?
            .output
        {
            return Err(local_disk::Error::Busy(None));
        }
        Ok(())
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        let cells = self.cells.clone();
        let ticket = self.ticket;
        self.tracker.spawn(async move{
            if let Err(error)=write::<Release>(&cells,ticket).await{
                tracing::error!(attempt=%ticket.attempt,%error,"Managed upload release requires reconciliation");
            }
        });
    }
}
