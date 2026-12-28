use crate::cells::billing::inventory::{Find, Header, Lookup, Origin};
use serde::{Deserialize, Serialize};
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
        let load = async |id| -> Result<Header, Error> {
            window
                .cells
                .query::<Lookup>(crate::cells::Address::Billing, None, Find::Payload(id))
                .await?
                .output
                .ok_or(Error::Reconcile)
        };
        let old = load(previous.payload_baseline).await?;
        let new = load(scope.payload_baseline).await?;
        let (g, a) = old.complete().ok_or(Error::Reconcile)?;
        let (next, b) = new.complete().ok_or(Error::Reconcile)?;
        let pos = g.projected.as_ref().ok_or(Error::Reconcile)?;
        let identical = pos.step == previous.payload_step
            && a.id == previous.asset_baseline
            && b.id == scope.asset_baseline
            && old.prefix == new.prefix
            && old.provider == new.provider
            && pos.digest == next.root
            && pos.sequence == next.sequence
            && b.head == (previous.asset_sequence, previous.asset_digest.clone())
            && (new.origin == Origin::Restored(terminal.event)
                || next.completed.min(b.completed) >= Some(self.committed_at_ms));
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
        let source = next.sequence;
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
