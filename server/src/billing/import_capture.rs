use crate::cells::billing::inventory::{Change, Find, Header, Lookup, Origin};
use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, CapsuleRepositoryCapture, open_view_from_committed_frontier,
};
use crab_storage::ETag;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogRecord, CatalogStore, RepositoryApplicationState},
    cells::repository::git_publication::BillingPosition,
    integrity,
    server::Server,
};

use super::{
    Billing, Error,
    payload_projection::Projection,
    payloads::{PayloadWriter, check_cancel, history},
    storage_coverage::has_origin_token,
};

impl Billing {
    pub(crate) async fn capture_import(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: Uuid,
    ) -> Result<bool, Error> {
        let record = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        let Some(organization) = record
            .organization_id()
            .filter(|_| record.personal_namespace().is_none())
        else {
            return Ok(false);
        };
        let active = self
            .account(organization)
            .await?
            .is_some_and(|a| a.activated_at.is_some());
        if !active || record.application == RepositoryApplicationState::CellReady {
            return Ok(false);
        }
        if record.application != RepositoryApplicationState::GitImportPending
            || record.ownership_epoch != 0
            || record.placement_generation != 1
            || record.prefix != format!("git-imports/{repository}")
        {
            return Err(Error::Reconcile);
        }
        let provider = &catalog.root().provider_namespace;
        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let scope = crate::cells::billing::physical::Target {
            repository,
            organization,
            epoch: 0,
            generation: 1,
        };
        if let Some(h) = self.header(scope, provider, layout.repo_prefix()).await? {
            return if matches!(h.origin, Origin::Imported(_)) {
                Ok(true)
            } else {
                Err(Error::Reconcile)
            };
        }
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let position = || cells.query::<BillingPosition>(repository, None, ());
        let git = position().await?.output.ok_or(Error::Reconcile)?;
        let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        let tag = root.etag().clone();
        if !has_origin_token(tag.e_tag.as_deref(), tag.version.as_deref()) {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;

        let view = capture.metadata_view(read_limits()).await?;
        if view.refs().is_empty() {
            return Err(Error::Reconcile);
        }
        // The import destination is private to the job until CellReady.
        // A fork copies Git data and LFS/Xet objects, with no release or discussion assets.
        super::inception::require_empty_assets(&cells, repository).await?;
        let after = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        if after.record().digest() != view.root().digest()
            || after.etag() != &tag
            || position().await?.output != Some(git)
        {
            return Err(Error::Reconcile);
        }

        let mut h = Header::new(
            scope,
            provider,
            layout.repo_prefix(),
            Origin::Imported(None),
        );
        h.pin_git(self, &capture, &view, git, tag).await?;
        h.pin_asset(Uuid::now_v7(), (0, None), None);
        self.open_header(h).await?;
        Ok(true)
    }

    pub(super) async fn complete_import(
        &self,
        catalog: &CatalogStore,
        record: &CatalogRecord,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        let Some(published) = record.import_published_at_ms else {
            return Ok(true);
        };
        let prefix = catalog
            .root()
            .repository_prefix(&record.prefix)
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let Some(h) = self
            .read::<Lookup>(Find::Epoch(record.id, 0, generation))
            .await?
        else {
            return Ok(true);
        };
        if h.origin != Origin::Imported(None)
            || Some(h.scope.organization) != record.organization_id()
        {
            return Ok(true);
        }
        if h.provider != catalog.root().provider_namespace || h.prefix != prefix {
            return Err(Error::Reconcile);
        }
        let g = h.git.ok_or(Error::Reconcile)?;
        let id = g.id;
        let position = g.sequence;
        let raw = self.root_bytes(record.id, &g.root, g.size).await?;
        let root = RootSnapshot::from_provider_observation(
            raw.into(),
            ETag {
                e_tag: g.etag,
                version: g.version,
            },
        )
        .map_err(Error::PublicationRecord)?;
        if root.record().digest() != g.root {
            return Err(Error::Reconcile);
        }
        let layout = catalog.root().repository_layout(prefix);
        let heads: Vec<_> = Projection::heads(self, id, crate::cells::billing::payload::INITIAL)
            .await?
            .into_values()
            .collect();
        let view = open_view_from_committed_frontier(&layout, root, &heads, read_limits()).await?;
        if view.state_digest() != g.view {
            return Err(Error::Reconcile);
        }
        let retirement_event: Option<Uuid> = h.retired;
        let sources = history(&layout, &view).await?;
        let mut writer = PayloadWriter::new(
            self,
            &layout,
            cancellation,
            id,
            position,
            None,
            retirement_event,
        );
        let Some(end) = writer.scan_baseline(&view, sources, g.next).await? else {
            return Ok(false);
        };
        check_cancel(cancellation)?;
        // The catalog CAS made the repository available. Inventory from the
        // earlier pin becomes billable only once that cut can be audited.
        let published = i64::try_from(published).map_err(|_| Error::Reconcile)?;
        self.inventory(Change::Imported(id, end, retirement_event, published))
            .await
    }
}

fn read_limits() -> CapsuleReadLimits {
    CapsuleReadLimits {
        max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
        max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
    }
}
