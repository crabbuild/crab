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
    committed_at_ms: i64,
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
        let recorded: bool = query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM crab_billing_repository_lifecycle deleted
                JOIN crab_billing_repository_lifecycle restored USING (organization,repository)
                WHERE deleted.organization=$1 AND deleted.repository=$2
                  AND deleted.ownership_epoch=$3 AND deleted.action='deleted' AND deleted.event=$4
                  AND restored.ownership_epoch=$5 AND restored.action='restored' AND restored.event=$6
                  AND restored.recorded_at_ms <= $7 AND deleted.catalog_revision < restored.catalog_revision
                  AND NOT EXISTS (SELECT 1 FROM crab_billing_repository_lifecycle other
                    WHERE other.organization=$1 AND other.repository=$2
                      AND other.catalog_revision > deleted.catalog_revision
                      AND other.catalog_revision < restored.catalog_revision))",
        ).bind(window.payer).bind(scope.repository).bind(previous.ownership_epoch).bind(terminal.event)
            .bind(scope.ownership_epoch).bind(self.event).bind(self.committed_at_ms)
            .fetch_one(&mut *tx).await?;
        if !recorded {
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
            .fetch_one(tx)
            .await?;
        if !identical {
            return Err(Error::Reconcile);
        }
        Ok(self.committed_at_ms)
    }
}
