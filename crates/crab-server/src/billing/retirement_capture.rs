use crate::cells::billing::inventory::{Change, Find, Lookup};
use std::{collections::HashSet, time::Duration};

use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use futures_util::{StreamExt, stream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogDocument, CatalogStore, deletion::DeletedRepository},
    cells::repository::{asset_retention, git_publication::BillingPosition},
    repository::{Repository, catalog::materialize_record},
    server::Server,
};

use super::{Billing, Error, payload_projection::Projection, storage_coverage::native_heads_match};

const CAPTURE_BUDGET: Duration = Duration::from_secs(12 * 60);

pub(super) struct RetirementCut {
    pub(super) event: Uuid,
    pub(super) git: i64,
    pub(super) root: RootSnapshot,
    pub(super) assets: i64,
    pub(super) asset_digest: Option<String>,
}

impl Billing {
    pub(super) async fn capture_retired_repositories(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        accounts: &HashSet<Uuid>,
    ) {
        let candidates = snapshot.deleted_repositories.iter().filter(|entry| {
            !entry.retired_for_removal
                && entry.repository.personal_namespace().is_none()
                && entry
                    .repository
                    .organization_id()
                    .is_some_and(|id| accounts.contains(&id))
        });
        stream::iter(candidates)
            .for_each_concurrent(2, |entry| async move {
                let cancel = server.cancellation.child_token();
                let work = self.capture_retired_repository(server, catalog, entry, &cancel);
                tokio::pin!(work);
                tokio::select! {
                    result = &mut work => {
                        if let Err(error) = result && !cancel.is_cancelled() {
                            tracing::warn!(repository_id = %entry.repository.id, %error, "Retired storage projection deferred");
                        }
                    }
                    () = tokio::time::sleep(CAPTURE_BUDGET) => {
                        cancel.cancel();
                        let _ = work.await;
                    }
                }
            })
            .await;
    }

    async fn capture_retired_repository(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        deleted: &DeletedRepository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let record = &deleted.repository;
        let organization = record.organization_id().ok_or(Error::Reconcile)?;
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let prefix = catalog
            .root()
            .repository_prefix(&record.prefix)
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let _permit = tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            permit = server.maintenance_admission.acquire() => permit.map_err(|_| crab_read::ReadError::Cancelled)?,
        };
        if !self.complete_import(catalog, record, cancel).await? {
            return Ok(());
        }
        if !self
            .complete_transfer(
                server,
                catalog,
                record,
                i64::from(record.ownership_epoch) - 1,
                cancel,
            )
            .await?
        {
            return Ok(());
        }
        // The tombstone reserves the next epoch. A restore attempt that
        // pinned it but failed its catalog CAS never became visible.
        if !self
            .complete_restoration(
                server,
                catalog,
                record,
                i64::from(record.ownership_epoch) - 1,
                cancel,
            )
            .await?
        {
            return Ok(());
        }
        let history = self
            .lifecycle(super::lifecycle::Scope::Repository(organization, record.id))
            .await?;
        let Some(deletion) =
            history.deletion(i64::from(record.ownership_epoch), deleted.deleted_at_ms)?
        else {
            return Ok(());
        };
        let event = deletion.event;
        let epoch = deletion.ownership_epoch;
        if self
            .account(organization)
            .await?
            .is_none_or(|a| a.activated_at.is_none())
        {
            return Ok(());
        }
        let scope = crate::cells::billing::physical::Target {
            repository: record.id,
            organization,
            epoch,
            generation,
        };
        let saved = self
            .header(scope, &catalog.root().provider_namespace, &prefix)
            .await?
            .filter(|h| h.retired == Some(event) && !h.sealed)
            .and_then(|h| h.complete().map(|(g, a)| (g.id, a.id)));
        let Some((payload, asset)) = saved else {
            return Ok(());
        };
        if !still_deleted(catalog, deleted).await? {
            return Ok(());
        }
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(epoch).map_err(|_| Error::Reconcile)?;
        let repository = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let Some(git) = cells
            .query::<BillingPosition>(repository.id, None, ())
            .await?
            .output
        else {
            return Ok(());
        };
        let root = load_root(&repository.layout)
            .await
            .map_err(Error::PublicationRecord)?;
        let assets = cells
            .query::<asset_retention::List>(repository.id, None, 0)
            .await?
            .output
            .head;
        let head = cells
            .query::<asset_retention::List>(repository.id, None, assets)
            .await?
            .output;
        if head.head != assets
            || !head.receipts.is_empty()
            || (assets == 0) != head.anchor.is_none()
        {
            return Ok(());
        }
        let cut = RetirementCut {
            event,
            git,
            root: root.clone(),
            assets,
            asset_digest: head.anchor,
        };
        if !still_deleted(catalog, deleted).await? {
            return Ok(());
        }
        let captured = CapsuleRepositoryCapture::from_root(repository.layout.clone(), root).await?;
        if !native_heads_match(
            &cells,
            &repository,
            cut.git,
            cut.root.record().digest(),
            cut.assets,
            cut.asset_digest.as_deref(),
        )
        .await?
        {
            return Ok(());
        }

        self.replay_retired_cut(server, catalog, &repository, &cut, cancel)
            .await?;
        if cancel.is_cancelled()
            || !native_heads_match(
                &cells,
                &repository,
                cut.git,
                cut.root.record().digest(),
                cut.assets,
                cut.asset_digest.as_deref(),
            )
            .await?
            || !still_deleted(catalog, deleted).await?
        {
            return Ok(());
        }
        let caught_up = self
            .read::<Lookup>(Find::Payload(payload))
            .await?
            .and_then(|h| h.git)
            .and_then(|g| g.projected)
            .is_some_and(|p| p.sequence == cut.git && p.digest == cut.root.record().digest());
        if !caught_up {
            return Ok(());
        }
        let mut projected = Projection::heads(self, payload, i64::MAX).await?;
        for head in captured.committed_ref_heads() {
            let head = head?;
            if projected.remove(head.ref_name()).as_ref() != Some(&head) {
                return Err(Error::Reconcile);
            }
        }
        if !projected.is_empty() {
            return Err(Error::Reconcile);
        }
        cut.record_verified(self, payload, asset).await?;
        Ok(())
    }

    pub(super) async fn replay_retired_cut(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: &Repository,
        cut: &RetirementCut,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let organization = repository.owning_organization().ok_or(Error::Reconcile)?;
        // The old scope can only reach its captured positions, even if a
        // restored epoch has already accepted more Git and asset writes.
        self.observe_asset_retention(&cells, repository.id).await?;
        self.project_asset_retention(catalog, repository, Some(cut))
            .await?;
        if let Some(projection) =
            Projection::load(self, catalog, repository, organization, Some(cut.event)).await?
        {
            projection
                .replay(self, catalog, repository, cancel, Some(cut))
                .await?;
        }
        Ok(())
    }
}

impl RetirementCut {
    pub(super) async fn record_verified(
        &self,
        billing: &Billing,

        payload: Uuid,
        asset: Uuid,
    ) -> Result<bool, Error> {
        let cut = Change::Retire(
            payload,
            asset,
            self.event,
            self.git,
            self.root.record().digest().to_owned(),
            (self.assets, self.asset_digest.clone()),
        );
        billing.inventory(cut).await
    }
}

async fn still_deleted(
    catalog: &CatalogStore,
    expected: &DeletedRepository,
) -> Result<bool, Error> {
    let (current, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
    Ok(current.deleted_repository(expected.repository.id) == Some(expected))
}
