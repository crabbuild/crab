use crate::cells::billing::inventory::{Handoff, Header, Move, Origin, Pending, Pin, Transfer};
use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use crab_storage::ETag;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogRecord, CatalogStore},
    cells::repository::{asset_retention, git_publication::BillingPosition},
    integrity,
    repository::{Repository, catalog::materialize_record, settings},
    server::Server,
};

use super::{
    Billing, Error, assets::matches_placement, payloads::check_cancel,
    restoration_capture::verify_custody, retirement_capture::RetirementCut,
    storage_coverage::has_origin_token,
};

use super::lifecycle::Scope;
use crate::cells::billing::physical::Target;

impl Billing {
    pub(crate) async fn accounts_can_transfer(
        &self,
        organizations: &[Uuid],
    ) -> Result<bool, Error> {
        for (index, &org) in organizations.iter().enumerate() {
            let Some(a) = self.account(org).await? else {
                return Ok(false);
            };
            if organizations[..index].contains(&org)
                || !a.payment_ready
                || a.activated_at.is_none_or(|at| at > a.observed_at)
                || a.cancellation_at.is_some_and(|at| at <= a.observed_at)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) async fn prepare_transfer(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: &Repository,
        destination: Uuid,
        revision: u64,
    ) -> Result<Uuid, Error> {
        let source = repository.owning_organization().ok_or(Error::Conflict)?;
        let record = catalog
            .current_repository(repository.id)
            .await
            .map_err(Error::AssetCatalog)?;
        if !matches_placement(catalog, &record, repository)
            || record.visibility.value.is_public()
            || !self.accounts_can_transfer(&[source, destination]).await?
        {
            return Err(Error::Conflict);
        }
        let epoch = i64::from(record.ownership_epoch);
        let next = i64::from(
            record
                .name_version()
                .checked_add(1)
                .ok_or(Error::Reconcile)?,
        );
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let provider = &catalog.root().provider_namespace;
        let layout = &repository.layout;
        let target = Target {
            repository: repository.id,
            organization: source,
            epoch,
            generation,
        };
        let old = self
            .header(target, provider, layout.repo_prefix())
            .await?
            .filter(|h| h.retired.is_none())
            .ok_or(Error::Conflict)?;
        let (git_base, asset_base) = old.complete().ok_or(Error::Conflict)?;
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let position = || cells.query::<BillingPosition>(repository.id, None, ());
        let git = position().await?.output.ok_or(Error::Reconcile)?;
        let root = load_root(layout).await.map_err(Error::PublicationRecord)?;
        let token = root.etag().clone();
        if !has_origin_token(token.e_tag.as_deref(), token.version.as_deref()) {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;

        let view = capture
            .metadata_view(CapsuleReadLimits {
                max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
            })
            .await?;
        let sequence = cells
            .query::<asset_retention::List>(repository.id, None, 0)
            .await?
            .output
            .head;
        let assets = cells
            .query::<asset_retention::List>(repository.id, None, sequence)
            .await?
            .output;
        let after = load_root(layout).await.map_err(Error::PublicationRecord)?;
        if assets.head != sequence
            || !assets.receipts.is_empty()
            || (sequence == 0) != assets.anchor.is_none()
            || after.record().digest() != view.root().digest()
            || after.etag() != &token
            || position().await?.output != Some(git)
        {
            return Err(Error::Reconcile);
        }

        let event = Uuid::now_v7();
        let to = Target {
            organization: destination,
            epoch: next,
            ..target
        };
        let mut incoming = Header::new(
            to,
            provider,
            layout.repo_prefix(),
            Origin::Transferred(event),
        );
        incoming.pin_git(self, &capture, &view, git, token).await?;
        incoming.pin_asset(Uuid::now_v7(), (sequence, assets.anchor), None);
        let pin = Pin {
            event,
            revision: i64::try_from(revision).map_err(|_| Error::Reconcile)?,
            source: target,
            payload: git_base.id,
            asset: asset_base.id,
            incoming,
            completed: false,
        };
        self.move_inventory(Move::Prepare(Box::new(pin))).await?;
        Ok(event)
    }

    async fn move_inventory(&self, operation: Move) -> Result<(), Error> {
        let outcome = super::write::<Transfer>(&self.cells, operation)
            .await?
            .output;
        super::capacity::accepted(outcome)
    }

    pub(super) async fn recover_pending_transfers(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        revision: u64,
        replayed: &[Uuid],
    ) -> Result<(), Error> {
        // Only a complete outgoing audit through a newer catalog revision
        // proves that the original acceptance lost its conditional write.
        let mut cursor: Option<(i64, Uuid)> = None;
        let mut remaining = 64;
        let through = i64::try_from(revision).map_err(|_| Error::Reconcile)?;
        loop {
            let pending = self.read::<Pending>((through, cursor)).await?;
            if pending.is_empty() {
                return Ok(());
            }
            let last = pending.len() < 64;
            // An accepted transfer can still be waiting for destination
            // baselines. Page past it without issuing one Cell read per pin.
            let epochs = pending
                .iter()
                .map(|&(_, repo, _, org, epoch)| (org, repo, epoch))
                .collect();
            let departed = self
                .read::<crate::cells::billing::lifecycle::Departed>(epochs)
                .await?;
            for (event, repository, prepared, payer, _) in pending {
                cursor = Some((prepared, event));
                check_cancel(&server.cancellation)?;
                if !replayed.contains(&payer) || departed.contains(&repository) {
                    continue;
                }
                if remaining == 0 {
                    return Ok(());
                }
                remaining -= 1;
                if prepared == through {
                    // On a quiet catalog, wait for the accepting handler to leave
                    // its lease and fence any delayed request at the same revision.
                    let Some(repo) = server.repositories.by_id(repository) else {
                        continue;
                    };
                    let fenced =
                        settings::with_ownership_lease(server, &repo, |cancel| async move {
                            if cancel.is_cancelled() {
                                return Ok(false);
                            }
                            catalog
                                .fence_transfer(revision, repository, event)
                                .await
                                .map_err(crate::app::repository_access_error)
                        })
                        .await
                        .map_err(|error| Error::RootMutation(Box::new(error)))?;
                    if !fenced {
                        continue;
                    }
                }

                self.move_inventory(Move::Discard(event)).await?;
            }
            if last {
                return Ok(());
            }
        }
    }

    pub(super) async fn complete_transfer(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        record: &CatalogRecord,
        through_epoch: i64,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        let Some(cutover) = record
            .billing_transfer
            .filter(|cutover| i64::from(cutover.epoch) <= through_epoch)
        else {
            return Ok(true);
        };
        let destination = record.organization_id().ok_or(Error::Reconcile)?;
        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let event = cutover.event;
        let Some(pin) = self.read::<Handoff>(event).await? else {
            return Ok(false);
        };
        let h = &pin.incoming;
        let to = Target {
            repository: record.id,
            organization: destination,
            epoch: i64::from(cutover.epoch),
            generation,
        };
        if !h.matches(to, &catalog.root().provider_namespace, layout.repo_prefix()) {
            return Ok(false);
        }
        let target = pin.source;
        let source = target.organization;
        let outgoing = self
            .lifecycle(Scope::Epoch(source, record.id, target.epoch))
            .await?;
        let incoming = self
            .lifecycle(Scope::Epoch(
                destination,
                record.id,
                i64::from(cutover.epoch),
            ))
            .await?;
        let revision = pin.revision.checked_add(1).ok_or(Error::Reconcile)?;
        let matching = |r: &&crate::cells::billing::lifecycle::Record| {
            r.event == event && r.revision == revision
        };
        let Some(sent) = outgoing
            .rows
            .iter()
            .filter(matching)
            .find(|r| r.action == "transferred_out")
        else {
            return Ok(false);
        };
        if !incoming
            .rows
            .iter()
            .filter(matching)
            .any(|r| r.action == "transferred_in" && r.recorded_at_ms == sent.recorded_at_ms)
        {
            return Ok(false);
        }
        if pin.completed {
            return Ok(true);
        }
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(target.epoch).map_err(|_| Error::Reconcile)?;
        outgoing.organization = Some(crate::catalog::OrganizationAccess {
            id: source,
            teams: Vec::new(),
        });
        let repo = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let (g, a) = h.pair().ok_or(Error::Reconcile)?;
        let raw = self.root_bytes(record.id, &g.root, g.size).await?;
        let token = ETag {
            e_tag: g.etag.clone(),
            version: g.version.clone(),
        };
        let root = RootSnapshot::from_provider_observation(raw.into(), token)
            .map_err(Error::PublicationRecord)?;
        if root.record().digest() != g.root {
            return Err(Error::Reconcile);
        }
        let cut = RetirementCut {
            event,
            root,
            git: g.sequence,
            assets: a.head.0,
            asset_digest: a.head.1.clone(),
        };
        self.replay_retired_cut(server, catalog, &repo, &cut, cancellation)
            .await?;
        check_cancel(cancellation)?;

        if !cut.record_verified(self, pin.payload, pin.asset).await? {
            return Ok(false);
        }
        self.fork_inventory(pin.payload, pin.asset, h).await?;
        verify_custody(self, &layout, g.id, a.id, cut.git).await?;
        self.move_inventory(Move::Complete(event)).await?;
        if let Some(live) = server.repositories.by_id(record.id)
            && !incoming.rows.iter().any(|row| row.outgoing())
            && cutover.epoch == record.ownership_epoch
            && matches_placement(catalog, record, &live)
        {
            self.project_asset_retention(catalog, &live, None).await?;
        }
        Ok(true)
    }
}
