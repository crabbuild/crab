use std::{collections::HashSet, time::Duration};

use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::{ObjectMeta, path::Path};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar, row::Row};
use uuid::Uuid;

use crate::{
    catalog::{CatalogRecord, CatalogStore, RepositoryApplicationState},
    cells::{
        CellClient,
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
        let accounts = query_scalar::<_, Uuid>("SELECT organization FROM crab_billing_accounts")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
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
        let (mut sequence, mut digest) = query_as::<_, (i64, String)>(
            "SELECT sequence, digest FROM crab_billing_asset_receipts
             WHERE repository = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(repository)
        .fetch_optional(&self.pool)
        .await?
        .map_or((0, None), |(sequence, digest)| (sequence, Some(digest)));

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
        let mut tx = self.pool.begin().await?;
        for receipt in page.receipts {
            sequence = sequence.checked_add(1).ok_or(Error::Reconcile)?;
            if receipt.sequence != sequence || receipt.previous != digest {
                return Err(Error::Reconcile);
            }
            let next_digest = receipt.digest()?;
            let body = serde_json::to_string(&receipt).map_err(Error::AssetReceiptEncoding)?;
            let saved = query(
                "INSERT INTO crab_billing_asset_receipts AS stored (repository, sequence, digest, receipt)
                 VALUES ($1, $2, $3, $4::text::jsonb)
                 ON CONFLICT (repository, sequence) DO UPDATE SET digest = EXCLUDED.digest
                 WHERE stored.digest = EXCLUDED.digest AND stored.receipt = EXCLUDED.receipt",
            )
            .bind(repository)
            .bind(sequence)
            .bind(&next_digest)
            .bind(body)
            .execute(&mut *tx)
            .await?;
            if saved.rows_affected() != 1 {
                return Err(Error::Reconcile);
            }
            digest = Some(next_digest);
        }
        tx.commit().await?;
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
            let stored = query(
                "SELECT id, head_sequence, head_digest, cursor,
                    (completed_at IS NOT NULL OR EXISTS (
                        SELECT 1 FROM crab_billing_restoration_captures c WHERE c.asset_baseline=b.id
                    )) AS captured,
                    (organization, ownership_epoch, placement_generation, provider_namespace, prefix)
                        = ($2, $3, $4, $5, $6) AS matching
                 FROM crab_billing_asset_baselines b WHERE repository = $1 AND retirement_event IS NULL",
            )
            .bind(repository.id).bind(organization).bind(epoch).bind(generation).bind(provider).bind(prefix)
            .fetch_optional(&self.pool).await?;
            let (id, previous, resume) = if let Some(stored) = stored {
                if !stored.try_get::<bool, _>("matching")? {
                    return Err(Error::Reconcile);
                }
                if stored.try_get::<bool, _>("captured")? {
                    return Ok(());
                }
                let cursor: String = stored.try_get("cursor")?;
                let head = stored
                    .try_get::<Option<String>, _>("head_digest")?
                    .map(|digest| {
                        Ok::<_, sqlx_core::error::Error>(Head {
                            sequence: stored.try_get("head_sequence")?,
                            digest,
                        })
                    })
                    .transpose()?;
                let resume = Continuation {
                    head,
                    cursor: serde_json::from_str(&cursor).map_err(Error::AssetReceiptEncoding)?,
                };
                (stored.try_get::<Uuid, _>("id")?, Some(cursor), Some(resume))
            } else {
                // The receiver must start from its pinned handoff even when
                // writes have already advanced both native positions.
                let transfer: bool = query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM crab_billing_repository_lifecycle
                       WHERE repository=$1 AND organization=$2 AND ownership_epoch=$3 AND action='transferred_in')",
                ).bind(repository.id).bind(organization).bind(epoch).fetch_one(&self.pool).await?;
                if transfer {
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
                query(
                    "DELETE FROM crab_billing_asset_baselines
                        WHERE id = $1 AND cursor = $2 AND completed_at IS NULL AND retirement_event IS NULL",
                )
                .bind(id)
                .bind(previous.as_deref())
                .execute(&self.pool)
                .await?;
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
                    let captured: Option<String> = query_scalar(
                        "SELECT digest FROM crab_billing_asset_receipts WHERE repository = $1 AND sequence = $2",
                    ).bind(repository.id).bind(head.sequence).fetch_optional(&self.pool).await?;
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
            let mut tx = self.pool.begin().await?;
            if previous.is_none() {
                super::lifecycle::lock_lifecycle(organization, &mut tx).await?;
            }
            let changed = if let Some(previous) = previous {
                query(
                    "UPDATE crab_billing_asset_baselines
                     SET cursor = $3, completed_at = CASE WHEN $3::text IS NULL THEN statement_timestamp() END
                     WHERE id = $1 AND cursor = $2 AND completed_at IS NULL AND retirement_event IS NULL",
                ).bind(id).bind(previous).bind(next.as_deref()).execute(&mut *tx).await?
            } else {
                let sequence = page.head.as_ref().map_or(0, |head| head.sequence);
                let digest = page.head.as_ref().map(|head| head.digest.as_str());
                query(
                    "INSERT INTO crab_billing_asset_baselines
                     (id, repository, organization, ownership_epoch, placement_generation, provider_namespace,
                      prefix, head_sequence, head_digest, cursor, completed_at)
                     SELECT $1::uuid, $2::uuid, $3::uuid, $4::bigint, $5::bigint,
                         $6::text, $7::text, $8::bigint, $9::text, $10::text,
                         CASE WHEN $10::text IS NULL THEN statement_timestamp() END
                     WHERE NOT EXISTS (
                         SELECT 1 FROM crab_billing_repository_lifecycle
                         WHERE organization = $3 AND repository = $2 AND ownership_epoch = $4
                           AND action IN ('deleted','transferred_out','transferred_in')
                     ) ON CONFLICT DO NOTHING",
                )
                .bind(id).bind(repository.id).bind(organization).bind(epoch).bind(generation).bind(provider)
                .bind(prefix).bind(sequence).bind(digest).bind(next.as_deref())
                .execute(&mut *tx).await?
            };
            if changed.rows_affected() == 0 {
                continue;
            }
            for (reference, key, sha, meta) in references {
                // Release records can reference the same physical object.
                // A conflicting observation leaves the whole page provisional.
                let saved = query(
                    "INSERT INTO crab_billing_asset_baseline_objects AS observed
                       (baseline, object_key, sha256, encoded_bytes, provider_etag, provider_version,
                        provider_last_modified_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (baseline, object_key) DO UPDATE SET object_key = EXCLUDED.object_key
                     WHERE (observed.sha256, observed.encoded_bytes, observed.provider_etag,
                            observed.provider_version, observed.provider_last_modified_ms)
                       IS NOT DISTINCT FROM (EXCLUDED.sha256, EXCLUDED.encoded_bytes, EXCLUDED.provider_etag,
                                             EXCLUDED.provider_version, EXCLUDED.provider_last_modified_ms)",
                ).bind(id).bind(key.as_ref()).bind(sha)
                    .bind(i64::try_from(meta.size).map_err(|_| Error::Reconcile)?)
                    .bind(meta.e_tag).bind(meta.version).bind(meta.last_modified.timestamp_millis())
                    .execute(&mut *tx).await?;
                if saved.rows_affected() != 1 {
                    return Err(Error::Reconcile);
                }
                query(
                    "INSERT INTO crab_billing_asset_baseline_references (baseline, reference, object_key)
                     VALUES ($1, $2, $3)",
                ).bind(id).bind(reference).bind(key.as_ref()).execute(&mut *tx).await?;
            }
            tx.commit().await?;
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
