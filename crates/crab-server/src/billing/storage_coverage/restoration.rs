use serde::{Deserialize, Serialize};
use sqlx_core::query_scalar::query_scalar;
use sqlx_postgres::PgConnection;
use uuid::Uuid;

use super::{Error, Scope, Window};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Restoration {
    pub(super) event: Uuid,
    previous_epoch: i64,
    pub(super) committed_at_ms: i64,
}

impl Restoration {
    pub(super) fn predecessor<'a>(&self, scope: &Scope, scopes: &'a [Scope]) -> Option<&'a Scope> {
        if self.previous_epoch >= scope.ownership_epoch || self.committed_at_ms <= 0 {
            return None;
        }
        let position = scopes
            .binary_search_by_key(
                &(
                    scope.repository,
                    self.previous_epoch,
                    scope.placement_generation,
                ),
                |row| {
                    (
                        row.repository,
                        row.ownership_epoch,
                        row.placement_generation,
                    )
                },
            )
            .ok()?;
        let previous = &scopes[position];
        let terminal = previous.retirement.as_ref()?;
        (terminal.committed_at_ms <= self.committed_at_ms).then_some(previous)
    }

    pub(super) async fn verify(
        &self,
        tx: &mut PgConnection,
        window: &Window,
        scope: &Scope,
        previous: &Scope,
    ) -> Result<i64, Error> {
        let terminal = previous.retirement.as_ref().ok_or(Error::Reconcile)?;
        let (deleted, restored) = window
            .history
            .predecessor(scope.repository, scope.ownership_epoch, terminal.event)
            .ok_or(Error::Reconcile)?;
        if deleted.ownership_epoch != previous.ownership_epoch
            || restored.event != self.event
            || restored.recorded_at_ms > self.committed_at_ms
        {
            return Err(Error::Reconcile);
        }

        // The incoming inventory must be the outgoing terminal inventory. Its
        // original capture, including each ref head, stays distinct from the
        // projection that follows subsequent writes in the restored epoch.
        let identical: bool = query_scalar(include_str!("restored_inventory.sql"))
            .bind(previous.payload_baseline)
            .bind(previous.asset_baseline)
            .bind(scope.payload_baseline)
            .bind(scope.asset_baseline)
            .bind(previous.payload_step)
            .bind(previous.asset_sequence)
            .bind(self.committed_at_ms)
            .bind(terminal.event)
            .bind(&previous.asset_digest)
            .fetch_one(&mut *tx)
            .await?;
        let assets = (
            previous.asset_baseline,
            scope.asset_baseline,
            (previous.asset_sequence, previous.asset_digest.clone()),
        );
        if !window
            .cells
            .query::<crate::cells::billing::assets::Equivalent>(
                crate::cells::Address::Billing,
                None,
                assets,
            )
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        let source: i64 =
            query_scalar("SELECT source_sequence FROM crab_billing_payload_baselines WHERE id=$1")
                .bind(scope.payload_baseline)
                .fetch_one(&mut *tx)
                .await?;
        let input = (
            previous.payload_baseline,
            previous.payload_step,
            scope.payload_baseline,
            source,
        );
        if !window
            .cells
            .query::<crate::cells::billing::payload::Equivalent>(
                crate::cells::Address::Billing,
                None,
                input,
            )
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        if !identical {
            return Err(Error::Reconcile);
        }
        Ok(self.committed_at_ms)
    }
}
