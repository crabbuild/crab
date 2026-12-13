use std::collections::HashMap;

use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use uuid::Uuid;

use super::{Billing, Error, Upload};

impl Billing {
    pub(crate) async fn open_multipart(
        &self,
        payer: Uuid,
        repository: Uuid,
        upload: Uuid,
        initiated: u64,
    ) -> Result<(), Error> {
        query(
            "INSERT INTO crab_billing_multipart(upload,organization,repository,initiated)
               SELECT $1,organization,$3,$4 FROM crab_billing_upload_limits WHERE organization=$2",
        )
        .bind(upload)
        .bind(payer)
        .bind(repository)
        .bind(i64::try_from(initiated).map_err(|_| Error::Reconcile)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn multipart_sessions(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, bool>, Error> {
        let sessions: Vec<(Uuid, bool)> =
            query_as("SELECT upload,closing FROM crab_billing_multipart WHERE upload=ANY($1)")
                .bind(ids)
                .fetch_all(&self.pool)
                .await?;
        Ok(sessions.into_iter().collect())
    }

    // Creation can stop before the provider record exists. Lock the parent
    // against bind_part and recheck with a fresh snapshot before its cascade.
    // A session with even one ticket must go through provider cleanup.
    pub(crate) async fn prune_empty_multipart(&self, cutoff: u64) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let unused: Vec<Uuid> = query_scalar(
            "SELECT upload FROM crab_billing_multipart
             WHERE initiated<$1 AND NOT EXISTS (
                 SELECT FROM crab_billing_uploads WHERE multipart=upload)
             ORDER BY upload LIMIT 64 FOR UPDATE SKIP LOCKED",
        )
        .bind(i64::try_from(cutoff).map_err(|_| Error::Reconcile)?)
        .fetch_all(&mut *tx)
        .await?;
        if !unused.is_empty() {
            query(
                "DELETE FROM crab_billing_multipart WHERE upload=ANY($1)
                   AND NOT EXISTS (SELECT FROM crab_billing_uploads WHERE multipart=upload)",
            )
            .bind(&unused)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // Fence late writers before listing provider keys. Even when a previous
    // writer is still draining, commit the fence so a retry can finish.
    pub(crate) async fn close_multipart(&self, upload: Uuid) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        query("UPDATE crab_billing_multipart SET closing=true WHERE upload=$1")
            .bind(upload)
            .execute(&mut *tx)
            .await?;
        let busy: bool = query_scalar(
            "SELECT EXISTS (SELECT FROM crab_billing_uploads WHERE multipart=$1 AND NOT stored)",
        )
        .bind(upload)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if busy {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(crate) async fn release_multipart(&self, upload: Uuid) -> Result<(), Error> {
        // Delete the parent only after all provider deletes succeeded. Its
        // cascade returns capacity for every version of every uploaded part.
        query(
            "DELETE FROM crab_billing_multipart WHERE upload=$1 AND closing
               AND NOT EXISTS (SELECT FROM crab_billing_uploads WHERE multipart=$1 AND NOT stored)",
        )
        .bind(upload)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl Upload {
    pub(crate) async fn bind_part(&self, upload: Uuid, key: &str) -> Result<(), Error> {
        let ticket = &self.0;
        let bound = query(
            "WITH session AS (
                SELECT upload FROM crab_billing_multipart
                WHERE upload=$1 AND organization=$2 AND repository=$3 AND NOT closing FOR UPDATE
             )
             UPDATE crab_billing_uploads SET multipart=session.upload, part_key=$4
             FROM session WHERE attempt=$5 AND multipart IS NULL",
        )
        .bind(upload)
        .bind(ticket.payer)
        .bind(ticket.repository)
        .bind(key)
        .bind(ticket.attempt)
        .execute(&ticket.pool)
        .await?;
        if bound.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(crate) async fn retain_part(&self, upload: Uuid, bytes: u64) -> Result<(), Error> {
        let mut tx = self.0.pool.begin().await?;
        query("SELECT upload FROM crab_billing_multipart WHERE upload=$1 FOR UPDATE")
            .bind(upload)
            .fetch_one(&mut *tx)
            .await?;
        // Identical retries share a provider key. A replacement with a
        // different digest leaves the old bytes until the upload is swept.
        query(
            "DELETE FROM crab_billing_uploads old USING crab_billing_uploads new
               WHERE old.multipart=$1 AND new.multipart=old.multipart AND old.stored
               AND old.part_key=new.part_key AND new.attempt=$2",
        )
        .bind(upload)
        .bind(self.0.attempt)
        .execute(&mut *tx)
        .await?;
        let retained = query(
            "UPDATE crab_billing_uploads SET stored=true,reserved_bytes=$3
               WHERE multipart=$1 AND attempt=$2 AND NOT stored AND reserved_bytes >= $3",
        )
        .bind(upload)
        .bind(self.0.attempt)
        .bind(i64::try_from(bytes).map_err(|_| Error::Reconcile)?)
        .execute(&mut *tx)
        .await?;
        if retained.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }
}
