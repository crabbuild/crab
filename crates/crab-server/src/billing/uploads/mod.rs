use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::PgPool;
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

#[derive(Serialize)]
pub(crate) struct Pending {
    worker: Uuid,
    attempt: Uuid,
    repository: Uuid,
    started_at: i64,
    reserved_bytes: i64,
    multipart: Option<Uuid>,
    part_key: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    worker: Uuid,
    attempt: Uuid,
    reserved_bytes: i64,
    multipart: Option<Uuid>,
    audit_digest: String,
}

impl Billing {
    pub(crate) async fn pending_upload(
        &self,
        payer: Uuid,
        worker: Option<Uuid>,
    ) -> Result<Option<Pending>, Error> {
        let row = query_as::<_, (Uuid, Uuid, Uuid, i64, i64, Option<Uuid>, Option<String>)>(
            "SELECT worker, attempt, repository, floor(extract(epoch FROM started_at))::bigint,
                    reserved_bytes, multipart, part_key
             FROM crab_billing_uploads WHERE organization=$1 AND ($2::uuid IS NULL OR worker=$2) AND NOT stored
             ORDER BY started_at, attempt LIMIT 1",
        )
        .bind(payer)
        .bind(worker)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(worker, attempt, repository, started_at, reserved_bytes, multipart, part_key)| {
                Pending {
                    worker,
                    attempt,
                    repository,
                    started_at,
                    reserved_bytes,
                    multipart,
                    part_key,
                }
            },
        ))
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
        let mut tx = self.pool.begin().await?;
        // The operator fences the process and verifies drained I/O. Lock the
        // exact attempt against growth, part binding and concurrent recovery.
        let receipt = query(
            "INSERT INTO crab_billing_upload_recoveries
                (attempt, organization, repository, worker, reserved_bytes, multipart, part_key, started_at, audit_digest)
             SELECT attempt, organization, repository, worker, reserved_bytes, multipart, part_key, started_at, $6
             FROM crab_billing_uploads
             WHERE organization=$1 AND worker=$2 AND attempt=$3 AND reserved_bytes=$4
               AND multipart IS NOT DISTINCT FROM $5 AND NOT stored FOR UPDATE",
        )
        .bind(payer).bind(worker).bind(review.attempt).bind(review.reserved_bytes)
        .bind(review.multipart).bind(&review.audit_digest)
        .execute(&mut *tx).await?;
        if receipt.rows_affected() == 0 {
            // A concurrent review can commit while the row lock waits. Use
            // a fresh statement so an identical retry sees its receipt.
            let replay: bool = query_scalar(
                "SELECT EXISTS (SELECT FROM crab_billing_upload_recoveries
                 WHERE organization=$1 AND worker=$2 AND attempt=$3 AND reserved_bytes=$4
                   AND multipart IS NOT DISTINCT FROM $5 AND audit_digest=$6)",
            )
            .bind(payer)
            .bind(worker)
            .bind(review.attempt)
            .bind(review.reserved_bytes)
            .bind(review.multipart)
            .bind(&review.audit_digest)
            .fetch_one(&mut *tx)
            .await?;
            if !replay {
                return Err(Error::Conflict);
            }
        } else {
            // Even a failed PUT may have reached storage. Free the writer
            // slot but keep part bytes allocated until provider cleanup.
            let change = if review.multipart.is_some() {
                "UPDATE crab_billing_uploads SET stored=true WHERE attempt=$1"
            } else {
                "DELETE FROM crab_billing_uploads WHERE attempt=$1"
            };
            query(change).bind(review.attempt).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(review)
    }

    pub(crate) async fn upload_limits(&self, payer: Uuid) -> Result<Option<Status>, Error> {
        let row = query_as::<_, (i32, i64, i64, i64, i64)>(
            "SELECT max_concurrent,staging_bytes,count(attempt) FILTER (WHERE NOT stored),
                    COALESCE(sum(reserved_bytes),0)::bigint,
                    COALESCE(sum(reserved_bytes) FILTER (WHERE stored),0)::bigint
             FROM crab_billing_upload_limits l LEFT JOIN crab_billing_uploads USING(organization)
             WHERE organization=$1 GROUP BY l.organization",
        )
        .bind(payer)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(max_concurrent, staging_bytes, active, reserved_bytes, stored_part_bytes)| Status {
                limits: Limits {
                    max_concurrent,
                    staging_bytes,
                },
                active,
                reserved_bytes,
                stored_part_bytes,
            },
        ))
    }

    pub(crate) async fn set_upload_limits(
        &self,
        payer: Uuid,
        limits: &Limits,
    ) -> Result<(), Error> {
        let saved = query(
            "INSERT INTO crab_billing_upload_limits(organization,max_concurrent,staging_bytes)
             SELECT organization,$2,$3 FROM crab_billing_accounts WHERE organization=$1
             ON CONFLICT (organization) DO UPDATE SET max_concurrent=EXCLUDED.max_concurrent,
                 staging_bytes=EXCLUDED.staging_bytes",
        )
        .bind(payer)
        .bind(limits.max_concurrent)
        .bind(limits.staging_bytes)
        .execute(&self.pool)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tracing::info!(organization=%payer, limits.max_concurrent, limits.staging_bytes,
            "Updated managed upload limits");
        Ok(())
    }
}

pub(crate) struct Upload(Ticket);

struct Ticket {
    pool: PgPool,
    tracker: TaskTracker,
    payer: Uuid,
    repository: Uuid,
    worker: Uuid,
    attempt: Uuid,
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
            pool: self.pool.clone(),
            tracker: tracker.clone(),
            payer,
            repository,
            worker: self.worker,
            attempt: Uuid::now_v7(),
        };
        // Finish admission even if the caller disconnects in the middle of
        // COMMIT. A dropped task result then releases the accepted ticket.
        tracker
            .spawn(async move {
                if ticket.reserve(bytes, false).await? {
                    Ok(Some(Upload(ticket)))
                } else {
                    Ok(None)
                }
            })
            .await?
    }
}

impl Ticket {
    async fn reserve(&self, bytes: u64, resizing: bool) -> Result<bool, local_disk::Error> {
        let bytes = i64::try_from(bytes).map_err(|_| local_disk::Error::TooLarge)?;
        let result: Option<bool> =
            query_scalar("SELECT crab_billing_reserve_upload($1,$2,$3,$4,$5,$6)")
                .bind(self.payer)
                .bind(self.repository)
                .bind(self.worker)
                .bind(self.attempt)
                .bind(bytes)
                .bind(resizing)
                .fetch_one(&self.pool)
                .await
                .map_err(|source| local_disk::Error::Busy(Some(Box::new(source))))?;
        match result {
            Some(true) => Ok(true),
            None if !resizing => Ok(false),
            _ => Err(local_disk::Error::Busy(None)),
        }
    }
}

impl Upload {
    pub(crate) async fn resize(&self, bytes: u64) -> Result<(), local_disk::Error> {
        self.0.reserve(bytes, true).await.map(|_| ())
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        let pool = self.0.pool.clone();
        let attempt = self.0.attempt;
        self.0.tracker.spawn(async move {
            if let Err(error) =
                query("DELETE FROM crab_billing_uploads WHERE attempt=$1 AND multipart IS NULL")
                    .bind(attempt)
                    .execute(&pool)
                    .await
            {
                tracing::error!(%attempt, %error, "Managed upload release requires reconciliation");
            }
        });
    }
}
