use crate::cells::billing::inventory::{Change, Find, Header, Lookup, Origin};
use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use crab_storage::{ETag, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogDocument, CatalogStore, RepositoryApplicationState, deletion::Restore},
    cells::repository::{asset_retention, git_publication::BillingPosition},
    integrity,
    repository::catalog::materialize_record,
    server::Server,
};

use super::{
    Billing, Error, retirement_capture::RetirementCut, storage_coverage::has_origin_token,
};

impl Billing {
    pub(crate) async fn capture_restoration(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        restore: &Restore,
    ) -> Result<(), Error> {
        let Some(tombstone) = snapshot.deleted_repository(restore.repository) else {
            return Ok(());
        };
        if tombstone.repository.organization_id() != Some(restore.organization)
            || tombstone.operation != restore.operation
            || !tombstone.restorable(restore.now)
        {
            return Ok(());
        }
        let enrolled = self
            .account(restore.organization)
            .await?
            .is_some_and(|a| a.activated_at.is_some());
        if !enrolled {
            return Ok(());
        }
        // The current deletion can be present even when earlier audit
        // pages are still loading. Each anchor binds its exact deletion.
        self.replay_repository_lifecycle(catalog, snapshot, restore.organization)
            .await?;
        for entry in &snapshot.deleted_repositories {
            let record = &entry.repository;
            if entry.root != restore.repository
                || entry.operation != restore.operation
                || record.organization_id() != Some(restore.organization)
                || record.personal_namespace().is_some()
                || record.application != RepositoryApplicationState::CellReady
            {
                continue;
            }
            let repository = record.id;
            let epoch = i64::from(record.ownership_epoch);
            let generation =
                i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
            let organization = restore.organization;
            let provider = &catalog.root().provider_namespace;
            let layout = catalog.root().repository_layout(
                catalog
                    .root()
                    .repository_prefix(&record.prefix)
                    .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
            );
            let prefix = layout.repo_prefix();
            let history = self
                .lifecycle(super::lifecycle::Scope::Repository(
                    organization,
                    repository,
                ))
                .await?;
            let event = history
                .deletion(epoch, entry.deleted_at_ms)?
                .ok_or(Error::Reconcile)?
                .event;
            let scope = crate::cells::billing::physical::Target {
                repository,
                organization,
                epoch,
                generation,
            };
            if let Some(h) = self.header(scope, provider, prefix).await? {
                if h.origin != Origin::Restored(event) {
                    return Err(Error::Reconcile);
                }
                continue;
            }
            let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
            let position = || cells.query::<BillingPosition>(repository, None, ());
            let git = position().await?.output.ok_or(Error::Reconcile)?;
            let assets = cells
                .query::<asset_retention::List>(repository, None, 0)
                .await?
                .output
                .head;
            let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
            let root_digest = root.record().digest().to_owned();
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
            let current = cells
                .query::<asset_retention::List>(repository, None, assets)
                .await?
                .output;
            let asset_digest = current.anchor;
            let final_root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
            if current.head != assets
                || (assets == 0) != asset_digest.is_none()
                || !current.receipts.is_empty()
                || final_root.record().digest() != root_digest
                || final_root.etag() != &token
                || position().await?.output != Some(git)
            {
                return Err(Error::Reconcile);
            }

            // Pin the native cut before any replica can admit the new epoch.
            // Completing the inventory belongs to the retention worker.
            let mut h = Header::new(scope, provider, prefix, Origin::Restored(event));
            h.pin_git(self, &capture, &view, git, token).await?;
            h.pin_asset(Uuid::now_v7(), (assets, asset_digest), None);
            self.open_header(h).await?;
        }
        Ok(())
    }

    pub(super) async fn complete_restoration(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        record: &crate::catalog::CatalogRecord,
        through_epoch: i64,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        let organization = record.organization_id().ok_or(Error::Reconcile)?;
        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let Some(h) = self
            .read::<Lookup>(Find::Restoring(
                record.id,
                organization,
                through_epoch,
                generation,
            ))
            .await?
        else {
            return Ok(true);
        };
        if h.provider != catalog.root().provider_namespace || h.prefix != layout.repo_prefix() {
            return Err(Error::Reconcile);
        }
        let Origin::Restored(event) = h.origin else {
            return Err(Error::Reconcile);
        };
        let (g, a) = h.pair().ok_or(Error::Reconcile)?;
        let (payload, asset, epoch, git) = (g.id, a.id, h.scope.epoch, g.sequence);
        let (assets, asset_digest) = a.head.clone();
        let root = self.root_bytes(record.id, &g.root, g.size).await?;
        let (tag, version) = (g.etag.clone(), g.version.clone());
        let history = self
            .lifecycle(super::lifecycle::Scope::Repository(organization, record.id))
            .await?;
        let Some((deleted, _)) = history.predecessor(record.id, epoch, event) else {
            return Ok(false);
        };
        let outgoing_epoch = deleted.ownership_epoch;
        let old_scope = crate::cells::billing::physical::Target {
            epoch: outgoing_epoch,
            ..h.scope
        };
        let old = self
            .header(old_scope, &h.provider, &h.prefix)
            .await?
            .filter(|h| h.retired == Some(event))
            .and_then(|h| h.complete().map(|(g, a)| (g.id, a.id)));
        let Some((old_payload, old_asset)) = old else {
            return Ok(false);
        };
        let root = RootSnapshot::from_provider_observation(
            root.into(),
            ETag {
                e_tag: tag,
                version,
            },
        )
        .map_err(Error::PublicationRecord)?;
        let cut = RetirementCut {
            event,
            git,
            root,
            assets,
            asset_digest,
        };
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(outgoing_epoch).map_err(|_| Error::Reconcile)?;
        let repository = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        self.replay_retired_cut(server, catalog, &repository, &cut, cancellation)
            .await?;
        super::payloads::check_cancel(cancellation)?;

        if !cut.record_verified(self, old_payload, old_asset).await? {
            return Ok(false);
        }
        self.fork_inventory(old_payload, old_asset, &h).await?;
        verify_custody(self, &layout, payload, asset, git).await?;
        if !self.inventory(Change::Finish(payload, old_payload)).await? {
            return Ok(false);
        }
        if epoch == i64::from(record.ownership_epoch)
            && let Some(live) = server.repositories.by_id(record.id)
            && super::assets::matches_placement(catalog, record, &live)
        {
            self.project_asset_retention(catalog, &live, None).await?;
        }
        Ok(true)
    }
}

// A native head alone cannot distinguish a retained object from a provider
// rewrite at the same key. Verify the frozen inventory's physical identities
// before exposing either baseline to certification.
pub(super) async fn verify_custody(
    billing: &Billing,
    layout: &StoreLayout<Store>,
    payload: Uuid,
    asset: Uuid,
    git: i64,
) -> Result<(), Error> {
    use crate::cells::billing::payload::{Page, View};
    let mut after = None;
    let mut assets = false;
    loop {
        type CustodyObject = (String, i64, Option<String>, Option<String>, i64);
        let page: Vec<CustodyObject> = if assets {
            billing
                .read::<crate::cells::billing::assets::Objects>((asset, after))
                .await?
                .into_iter()
                .map(|(key, m)| {
                    (
                        key,
                        m.encoded_bytes,
                        m.provider_etag,
                        m.provider_version,
                        m.provider_last_modified_ms,
                    )
                })
                .collect()
        } else {
            let cursor = after.map(|s| (s, git));
            billing
                .read::<Page>((payload, View::Cut(git), cursor))
                .await?
                .into_iter()
                .map(|row| {
                    let m = row.metadata;
                    (row.object_key, m.encoded, m.etag, m.version, m.modified_ms)
                })
                .collect()
        };
        after = page.last().map(|o| o.0.clone());
        if after.is_none() {
            if assets {
                return Ok(());
            }
            assets = true;
            continue;
        }
        stream::iter(page)
            .map(|(key, size, tag, version, modified)| async move {
                let key = Path::parse(key).map_err(|_| Error::Reconcile)?;
                let current = layout
                    .store()
                    .head(&key)
                    .await
                    .map_err(Error::AssetStorage)?;
                if !has_origin_token(tag.as_deref(), version.as_deref())
                    || i64::try_from(current.size).ok() != Some(size)
                    || current.e_tag != tag
                    || current.version != version
                    || current.last_modified.timestamp_millis() != modified
                {
                    return Err(Error::Reconcile);
                }
                Ok(())
            })
            .buffer_unordered(8)
            .try_for_each(|()| async { Ok(()) })
            .await?;
    }
}
