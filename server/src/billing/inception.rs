use crate::cells::billing::inventory::{Header, Origin};
use crab_metadata::capsule_protocol::{RepositoryRoot, RootRecord, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use uuid::Uuid;

use crate::{
    catalog::CatalogStore,
    cells::repository::{asset_retention, git_publication::BillingPosition},
    integrity,
    server::Server,
};

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn record_repository_inception(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: Uuid,
    ) -> Result<(), Error> {
        let record = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        let Some(organization) = record.organization_id() else {
            return Ok(());
        };
        // Only the fresh browser allocation can prove its prefix had no
        // earlier retained contents. Imports and restored epochs use replay.
        if !record.is_fresh_browser_reservation() {
            return Ok(());
        }
        let active = self
            .account(organization)
            .await?
            .is_some_and(|a| a.activated_at.is_some());
        if !active {
            return Ok(());
        }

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
        let provider = &catalog.root().provider_namespace;
        if let Some(h) = self.header(scope, provider, layout.repo_prefix()).await? {
            return if matches!(h.origin, Origin::Empty(_)) {
                Ok(())
            } else {
                Err(Error::Reconcile)
            };
        }
        let current = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        if !current.is_fresh_browser_reservation()
            || current.organization_id() != Some(organization)
        {
            return Err(Error::Conflict);
        }
        let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        let initial = RepositoryRoot::initial(
            blake3::hash(repository.as_bytes()).to_hex().as_str(),
            root.record().root().head(),
        )
        .and_then(RootRecord::encode)
        .map_err(Error::PublicationRecord)?;
        if root.record().digest() != initial.digest() {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout, root).await?;
        if capture.committed_ref_heads().len() != 0 {
            return Err(Error::Reconcile);
        }
        let view = capture
            .metadata_view(CapsuleReadLimits {
                max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
            })
            .await?;

        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        if cells
            .query::<BillingPosition>(repository, None, ())
            .await?
            .output
            != Some(0)
        {
            return Err(Error::Reconcile);
        }
        // Use the repository Cell's clock for both baselines and the receipt.
        // Database skew can otherwise put inception after the first publication.
        let verified_ms = require_empty_assets(&cells, repository).await?;

        let mut h = Header::new(
            scope,
            provider,
            capture.layout().repo_prefix(),
            Origin::Empty(verified_ms),
        );
        h.pin_git(
            self,
            &capture,
            &view,
            0,
            crab_storage::ETag {
                e_tag: None,
                version: None,
            },
        )
        .await?;
        h.pin_asset(Uuid::now_v7(), (0, None), None);
        self.open_header(h).await
    }
}

pub(super) async fn require_empty_assets(
    cells: &crate::cells::CellClient,
    repository: Uuid,
) -> Result<i64, Error> {
    cells
        .query::<asset_retention::VerifyEmpty>(repository, None, ())
        .await?
        .output
        .ok_or(Error::Reconcile)
}
