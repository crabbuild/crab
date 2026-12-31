use crate::cells::billing::inventory::{Change, Header, Origin};
use std::{collections::HashSet, time::Duration};

use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::{ObjectMeta, path::Path};
use uuid::Uuid;

use crate::{
    catalog::{CatalogRecord, CatalogStore, RepositoryApplicationState},
    cells::{
        CellClient,
        billing::assets as native,
        repository::asset_retention::{Asset, Baseline, Continuation, Head, List, PAGE_SIZE, Page},
    },
    metrics::CaptureSource,
    repository::Repository,
    server::Server,
};

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn run_asset_capture(&self, server: &Server) {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                result = self.capture_assets(server) => {
                    if let Err(error) = result {
                        server.metrics.billing().capture_failure(CaptureSource::Asset);
                        tracing::warn!(%error, "Native asset retention capture deferred");
                    }
                }
            }
        }
    }

    pub(crate) async fn capture_assets(&self, server: &Server) -> Result<(), Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let accounts = self.payers().await?;
        if accounts.is_empty() {
            return Ok(());
        }
        let catalog = server.catalog().ok_or(Error::Reconcile)?;
        let (document, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        let ready = stream::iter(accounts).map(|organization| {
            let catalog = &catalog;
            let snapshot = document.as_ref();
            async move {
                match self.replay_repository_lifecycle(catalog, snapshot, organization).await {
                    Ok(true) => Some(organization),
                    Ok(false) => None,
                    Err(error) => {
                        server.metrics.billing().capture_failure(CaptureSource::Asset);
                        tracing::warn!(%organization, %error, "Catalog lifecycle replay deferred");
                        None
                    }
                }
            }
        }).buffer_unordered(4).filter_map(futures_util::future::ready).collect::<HashSet<_>>().await;
        let replayed = ready.iter().copied().collect::<Vec<_>>();
        if let Err(error) = self
            .recover_pending_transfers(server, &catalog, document.version, &replayed)
            .await
        {
            server
                .metrics
                .billing()
                .capture_failure(CaptureSource::Asset);
            tracing::warn!(%error, "Pending transfer recovery deferred");
        }
        let repositories = document.repositories.iter().filter_map(|record| {
            let repository = server.repositories.by_id(record.id)?;
            let organization = repository.owning_organization()?;
            if !ready.contains(&organization) {
                return None;
            }
            if !matches_placement(&catalog, record, &repository) {
                server.metrics.billing().capture_failure(CaptureSource::Asset);
                tracing::warn!(repository_id = %record.id, "Asset capture deferred pending catalog placement match");
                return None;
            }
            Some((repository, organization))
        });
        stream::iter(repositories)
            .for_each_concurrent(4, |(repository, organization)| {
                let cells = &cells;
                let catalog = &catalog;
                async move {
                    if let Err(error) = self.observe_asset_retention(cells, repository.id).await {
                        server.metrics.billing().capture_failure(CaptureSource::Asset);
                        tracing::warn!(repository_id = %repository.id, %error, "Asset retention observation deferred");
                        return;
                    }
                    if let Err(error) = self.capture_asset_baseline(catalog, cells, &repository, organization).await {
                        server.metrics.billing().capture_failure(CaptureSource::Asset);
                        tracing::warn!(repository_id = %repository.id, %error, "Asset baseline observation deferred");
                        return;
                    }
                    if let Err(error) = self.project_asset_retention(catalog, &repository, None).await {
                        server.metrics.billing().capture_failure(CaptureSource::Asset);
                        tracing::warn!(repository_id = %repository.id, %error, "Asset interval projection deferred");
                    }
                }
            })
            .await;
        Ok(())
    }

    pub(super) async fn observe_asset_retention(
        &self,
        cells: &CellClient,
        repository: Uuid,
    ) -> Result<(), Error> {
        let routed = cells.repository(repository)?;
        let (mut sequence, mut digest) = self.read::<native::Tail>(repository).await?;

        // Bound work per repository and resume from the persisted tail.
        for _ in 0..16 {
            let page = routed
                .client
                .query::<List>(&routed.target, None, sequence)
                .await?
                .output;
            let head = page.head;
            (sequence, digest) = self
                .persist_asset_page(repository, sequence, digest, page)
                .await?;
            if sequence == head {
                break;
            }
        }
        Ok(())
    }

    async fn persist_asset_page(
        &self,
        repository: Uuid,
        mut sequence: i64,
        mut digest: Option<String>,
        page: Page,
    ) -> Result<(i64, Option<String>), Error> {
        let count = usize::try_from(page.head.checked_sub(sequence).ok_or(Error::Reconcile)?)
            .map_err(|_| Error::Reconcile)?;
        if page.anchor != digest || page.receipts.len() != count.min(PAGE_SIZE) {
            return Err(Error::Reconcile);
        }
        if page.receipts.is_empty() {
            return Ok((sequence, digest));
        }
        let anchor = digest.clone();
        let mut receipts = Vec::with_capacity(page.receipts.len());
        for receipt in page.receipts {
            sequence = sequence.checked_add(1).ok_or(Error::Reconcile)?;
            if receipt.sequence != sequence || receipt.previous != digest {
                return Err(Error::Reconcile);
            }
            let next_digest = receipt.digest()?;
            receipts.push(native::Evidence {
                sequence,
                digest: next_digest.clone(),
                receipt: serde_json::to_value(receipt).map_err(Error::AssetReceiptEncoding)?,
                observed_ms: None,
            });
            digest = Some(next_digest);
        }
        if !super::write::<native::Capture>(&self.cells, (repository, anchor, receipts))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        Ok((sequence, digest))
    }

    async fn capture_asset_baseline(
        &self,
        catalog: &CatalogStore,
        cells: &CellClient,
        repository: &Repository,
        organization: Uuid,
    ) -> Result<(), Error> {
        let routed = cells.repository(repository.id)?;
        let epoch = i64::from(repository.ownership_epoch);
        let generation = i64::try_from(repository.identity.placement_generation())
            .map_err(|_| Error::Reconcile)?;
        let prefix = repository.layout.repo_prefix();
        let provider = &catalog.root().provider_namespace;
        // The cursor advances only with a committed page. Each sweep limits
        // provider requests even when a repository has a large asset catalog.
        for _ in 0..4 {
            let scope = crate::cells::billing::physical::Target {
                repository: repository.id,
                organization,
                epoch,
                generation,
            };
            let stored = self.header(scope, provider, prefix).await?;
            if stored
                .as_ref()
                .is_some_and(|h| h.retired.is_some() || h.origin != Origin::Scan)
            {
                return Ok(());
            }
            let (id, previous, resume) = if let Some(stored) = stored.and_then(|h| h.asset) {
                if stored.completed.is_some() {
                    return Ok(());
                }
                let cursor = stored.cursor.ok_or(Error::Reconcile)?;
                let head = stored.head.1.map(|digest| Head {
                    sequence: stored.head.0,
                    digest,
                });
                let resume = Continuation {
                    head,
                    cursor: serde_json::from_str(&cursor).map_err(Error::AssetReceiptEncoding)?,
                };
                (stored.id, Some(cursor), Some(resume))
            } else {
                // The receiver must start from its pinned handoff even when
                // writes have already advanced both native positions.
                let scope = super::lifecycle::Scope::Epoch(organization, repository.id, epoch);
                if self
                    .lifecycle(scope)
                    .await?
                    .rows
                    .iter()
                    .any(|r| r.action == "transferred_in")
                {
                    return Ok(());
                }
                (Uuid::now_v7(), None, None)
            };
            let page = routed
                .client
                .query::<Baseline>(routed.target, None, resume)
                .await?
                .output;
            let Some(page) = page else {
                // Another publication moved the head between pages. Discard
                // the provisional snapshot without touching mirrored receipts.
                if let Some(previous) = previous {
                    self.inventory(Change::ResetAsset(id, previous)).await?;
                }
                continue;
            };
            let references =
                stream::iter(page.references.into_iter().map(|reference| async move {
                    let sha = reference.sha256;
                    let target = asset_target(repository, &reference.asset, &sha)?;
                    if !target.retained {
                        return Err(Error::Reconcile);
                    }
                    let meta = verify_asset_size(repository, &target.key, reference.size).await?;
                    Ok((target.reference, target.key, sha, meta))
                }))
                .buffer_unordered(4)
                .try_collect::<Vec<_>>()
                .await?;
            let next = page
                .next
                .map(|cursor| serde_json::to_string(&cursor))
                .transpose()
                .map_err(Error::AssetReceiptEncoding)?;
            if next.is_none() {
                if let Some(head) = &page.head {
                    let captured = self
                        .read::<native::Receipts>((
                            repository.id,
                            head.sequence - 1,
                            Some(head.sequence),
                        ))
                        .await?
                        .pop()
                        .map(|e| e.digest);
                    if captured.as_deref() != Some(head.digest.as_str()) {
                        return Err(Error::Reconcile);
                    }
                }
                let current = catalog
                    .current_repository(repository.id)
                    .await
                    .map_err(Error::AssetCatalog)?;
                if !matches_placement(catalog, &current, repository) {
                    return Err(Error::Reconcile);
                }
            }
            let head = page
                .head
                .map_or((0, None), |h| (h.sequence, Some(h.digest)));
            let mut intervals = Vec::with_capacity(references.len());
            for (reference, key, sha256, meta) in references {
                let metadata = native::Metadata {
                    sha256,
                    encoded_bytes: i64::try_from(meta.size).map_err(|_| Error::Reconcile)?,
                    provider_etag: meta.e_tag,
                    provider_version: meta.version,
                    provider_last_modified_ms: meta.last_modified.timestamp_millis(),
                };
                intervals.push(native::Interval {
                    reference,
                    object_key: key.to_string(),
                    opened_sequence: head.0,
                    closed_sequence: None,
                    metadata,
                });
            }
            let mut h = Header::new(scope, provider, prefix, Origin::Scan);
            h.pin_asset(id, head, next.clone());
            if !self
                .inventory(Change::Open(Box::new(h), previous, intervals))
                .await?
            {
                continue;
            }
            if next.is_none() {
                return Ok(());
            }
        }
        Ok(())
    }
}

pub(super) struct AssetTarget {
    pub(super) reference: String,
    pub(super) key: Path,
    pub(super) retained: bool,
}

pub(super) fn asset_target(
    repository: &Repository,
    asset: &Asset,
    sha: &str,
) -> Result<AssetTarget, Error> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(Error::Reconcile);
    }
    Ok(match asset {
        Asset::Release {
            release,
            id,
            retained,
        } => AssetTarget {
            reference: format!("release/{release}/{id}"),
            key: repository
                .layout
                .repo_path(&crate::api::release_asset_path(sha)),
            retained: *retained,
        },
        Asset::Discussion { id } => AssetTarget {
            reference: format!("discussion/{id}"),
            key: crate::api::discussion_attachments::object_path(repository, *id),
            retained: true,
        },
    })
}

pub(super) async fn verify_asset_size(
    repository: &Repository,
    key: &Path,
    expected: u64,
) -> Result<ObjectMeta, Error> {
    let meta = repository
        .layout
        .store()
        .head(key)
        .await
        .map_err(Error::AssetStorage)?;
    if meta.size != expected {
        return Err(Error::Reconcile);
    }
    Ok(meta)
}

pub(super) fn matches_placement(
    catalog: &CatalogStore,
    record: &CatalogRecord,
    repository: &Repository,
) -> bool {
    record.id == repository.id
        && record.application == RepositoryApplicationState::CellReady
        && record.organization_id() == repository.owning_organization()
        && record.ownership_epoch == repository.ownership_epoch
        && repository.matches_catalog_origin(
            catalog.root(),
            record.placement_generation,
            &record.prefix,
        )
}

pub(super) async fn clocks(
    cells: &CellClient,
    repo: Uuid,
    mut after: i64,
    through: i64,
) -> Result<Vec<native::Clock>, Error> {
    let mut result = Vec::new();
    while after < through {
        let page = cells
            .query::<native::Clocks>(crate::cells::Address::Billing, None, (repo, after, through))
            .await?
            .output;
        let Some(last) = page.last() else { break };
        after = last.sequence;
        let done = page.len() < 256;
        result.extend(page);
        if done {
            break;
        }
    }
    Ok(result)
}
