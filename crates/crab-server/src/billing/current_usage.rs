use crate::cells::billing::{assets, payload, physical::Target};
use serde::Serialize;
use sqlx_core::query_as::query_as;
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::server::Server;

use super::{
    Account, Billing, Error,
    assets::matches_placement,
    quantity,
    rating::{self, GIB, Period},
};

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingCurrentUsage {
    period_start: i64,
    period_end: i64,
    observed_through: i64,
    download_observed_at: Option<i64>,
    download_gib: Option<String>,
    remaining_download_gib: Option<String>,
    storage_gib_months: Option<String>,
    remaining_storage_gib_months: Option<String>,
    estimate_cents: Option<i64>,
}

impl Billing {
    pub(super) async fn current_usage(
        &self,
        server: &Server,
        organization: Uuid,
        period: Period,
        timestamp: i64,
        account: Option<&Account>,
    ) -> Result<(Option<BillingCurrentUsage>, Option<String>), Error> {
        let window = account
            .and_then(|account| {
                account
                    .activated_at
                    .map(|start| (start, account.cancellation_at))
            })
            .map(|(start, end)| {
                (
                    period.start.max(start),
                    period.end.min(end.unwrap_or(period.end)),
                )
            });
        let (start, end) = window.unwrap_or((period.end, period.end));
        use crate::cells::billing::usage::{Measure, Totals};
        let Totals {
            download,
            export,
            observed,
            incomplete,
            ..
        } = self
            .read::<Measure>((organization, period.start, start, end))
            .await?;
        let export = export
            .as_deref()
            .map(parse_quantity)
            .transpose()?
            .map(|bytes| quantity(bytes, GIB))
            .transpose()?;
        let through = timestamp.min(end);
        if through <= start {
            return Ok((None, export));
        }
        let download = download.as_deref().map(parse_quantity).transpose()?;
        let rated_download = if incomplete {
            None
        } else {
            Some(i64::try_from(download.unwrap_or(0)).map_err(|_| Error::InvalidPeriod)?)
        };
        // Keep issued invoices available when the provisional inventory is
        // too large. The deadline includes Cell reads as well as scope checks.
        let estimate = self.provisional_storage(server, organization, start, through);
        let stored = tokio::time::timeout(std::time::Duration::from_secs(2), estimate)
            .await
            .unwrap_or(Ok(None))?;
        let full = i128::from(period.end) - i128::from(period.start);
        let full_units = GIB * full;
        let (included_storage, included_download) =
            rating::included(i128::from(end) - i128::from(start));
        let estimate = stored
            .zip(rated_download)
            .map(|(stored, download)| rating::rate(period, start, end, stored, download)?.total())
            .transpose()?;
        Ok((
            Some(BillingCurrentUsage {
                period_start: period.start,
                period_end: period.end,
                observed_through: through,
                download_observed_at: observed,
                download_gib: download
                    .or(rated_download.map(i128::from))
                    .map(|bytes| quantity(bytes, GIB))
                    .transpose()?,
                remaining_download_gib: rated_download
                    .map(|bytes| {
                        quantity(
                            (included_download - i128::from(bytes) * full).max(0),
                            full_units,
                        )
                    })
                    .transpose()?,
                storage_gib_months: stored
                    .map(|seconds| quantity(seconds, full_units))
                    .transpose()?,
                remaining_storage_gib_months: stored
                    .map(|seconds| quantity((included_storage - seconds).max(0), full_units))
                    .transpose()?,
                estimate_cents: estimate,
            }),
            export,
        ))
    }

    async fn provisional_storage(
        &self,
        server: &Server,
        organization: Uuid,
        start: i64,
        through: i64,
    ) -> Result<Option<i128>, Error> {
        let Some(catalog) = server.catalog() else {
            return Ok(None);
        };
        let (snapshot, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        let history = self
            .lifecycle(super::lifecycle::Scope::Payer(organization))
            .await?;
        if !history.caught_up(snapshot.organization_audit_start(organization))? {
            return Ok(None);
        }
        let mut ids = Vec::new();
        let mut epochs = Vec::new();
        let mut placements = Vec::new();
        let mut prefixes = Vec::new();
        for record in snapshot
            .repositories
            .iter()
            .filter(|record| record.organization_id() == Some(organization))
        {
            let Some(repository) = server.repositories.by_id(record.id) else {
                return Ok(None);
            };
            if record.visibility.value.is_public()
                || !matches_placement(&catalog, record, &repository)
            {
                return Ok(None);
            }
            ids.push(record.id);
            epochs.push(i64::from(record.ownership_epoch));
            placements
                .push(i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?);
            prefixes.push(repository.layout.repo_prefix().to_owned());
        }
        #[derive(Serialize)]
        struct Snapshot {
            payload: Uuid,
            step: i64,
            asset: Uuid,
            sequence: i64,
            digest: Option<String>,
            pending: bool,
            #[serde(skip)]
            target: Target,
            base: i64,
            source: i64,
            namespace: String,
        }
        type RepositoryScope = (
            Uuid,
            i64,
            i64,
            i64,
            Uuid,
            Uuid,
            i64,
            i64,
            String,
            i64,
            String,
        );
        let repositories:Vec<RepositoryScope>=query_as("SELECT a.repository,a.ownership_epoch,a.placement_generation,a.head_sequence,
            a.id,p.id,p.projected_step,p.projected_sequence,p.projected_root_digest,p.source_sequence,p.provider_namespace
            FROM crab_billing_asset_baselines a JOIN crab_billing_payload_baselines p
            USING(organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
            WHERE a.organization=$1 AND a.completed_at IS NOT NULL AND p.completed_at IS NOT NULL AND p.projected_step IS NOT NULL
             AND p.source_sequence IS NOT NULL").bind(organization).fetch_all(&self.pool).await?;
        let mut snapshots = BTreeMap::new();
        for (
            repository,
            epoch,
            generation,
            base,
            asset,
            payload,
            step,
            git,
            root,
            source,
            namespace,
        ) in repositories
        {
            if history
                .epoch(repository, epoch)
                .iter()
                .any(|e| e.outgoing() && e.committed_ms.unwrap_or(e.recorded_at_ms) / 1000 <= start)
            {
                continue;
            }
            let target = Target {
                repository,
                organization,
                epoch,
                generation,
            };
            let Some((sequence, digest)) = self.read::<assets::Position>(asset).await? else {
                continue;
            };
            let pending = self.read::<payload::Pending>((target, git, root)).await?
                || self.read::<assets::Tail>(repository).await?.0 > sequence;
            snapshots.insert(
                payload,
                Snapshot {
                    payload,
                    step,
                    asset,
                    sequence,
                    digest,
                    pending,
                    target,
                    base,
                    source,
                    namespace,
                },
            );
        }
        let cuts = snapshots.values().collect::<Vec<_>>();
        type Window = (bool, Option<Uuid>, Option<i64>, Option<i64>);
        let scopes: Vec<Window> = query_as(include_str!("current_storage.sql"))
            .bind(organization)
            .bind(start)
            .bind(through)
            .bind(&catalog.root().provider_namespace)
            .bind(&ids)
            .bind(&epochs)
            .bind(&placements)
            .bind(&prefixes)
            .bind(&history.cursor)
            .bind(history.encoded()?)
            .bind(serde_json::to_string(&cuts).map_err(Error::LifecycleEncoding)?)
            .fetch_all(&self.pool)
            .await?;
        let mut spans = Vec::new();
        for (complete, baseline, since, until) in scopes {
            if !complete {
                return Ok(None);
            }
            let Some(baseline) = baseline else { continue };
            let s = snapshots.get(&baseline).ok_or(Error::Reconcile)?;
            let since = since.ok_or(Error::Reconcile)?;
            let until = until.ok_or(Error::Reconcile)?;
            for (asset, id, base, tip) in [
                (false, s.payload, s.source, s.step),
                (true, s.asset, s.base, s.sequence),
            ] {
                let times: BTreeMap<i64, i64> = if asset {
                    super::assets::clocks(&self.cells, s.target.repository, base, tip)
                        .await?
                        .into_iter()
                        .map(|c| (c.sequence, c.observed_by_ms))
                        .collect()
                } else {
                    super::payloads::clocks(&self.cells, s.target, id, base, tip)
                        .await?
                        .into_iter()
                        .filter_map(|c| Some((c.step, c.observed_at_ms.filter(|ms| *ms > 0)?)))
                        .collect()
                };
                let mut after = None;
                loop {
                    let page =
                        super::storage_coverage::interval_page(&self.cells, id, tip, asset, after)
                            .await?;
                    let last = page.len() < 128;
                    after = page.last().map(|r| (r.0.clone(), r.2));
                    for (_, key, opened, closed, bytes, etag, version) in page {
                        let open = if opened == base {
                            0
                        } else if let Some(t) = times.get(&opened) {
                            *t
                        } else {
                            return Ok(None);
                        };
                        let close = if let Some(step) = closed {
                            let Some(t) = times.get(&step) else {
                                return Ok(None);
                            };
                            *t
                        } else {
                            i64::MAX
                        };
                        if open > close {
                            return Ok(None);
                        }
                        let from = since.max(open / 1000);
                        let to = until.min(close / 1000);
                        if from >= to {
                            continue;
                        }
                        let Some(token) = version.filter(|v| !v.is_empty() && v != "null").or(etag)
                        else {
                            return Ok(None);
                        };
                        let mut hash = blake3::Hasher::new();
                        hash.update(&(s.namespace.len() as u64).to_le_bytes())
                            .update(s.namespace.as_bytes())
                            .update(key.as_bytes());
                        spans.push(Span {
                            object: *hash.finalize().as_bytes(),
                            source: *blake3::hash(token.as_bytes()).as_bytes(),
                            bytes,
                            from,
                            to,
                        });
                    }
                    if last {
                        break;
                    }
                }
            }
        }
        total(spans)
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Span {
    object: [u8; 32],
    from: i64,
    to: i64,
    source: [u8; 32],
    bytes: i64,
}

// References and ownership epochs can overlap. Charge the union of each
// physical object's intervals and withhold the estimate for conflicting tokens.
fn total(mut spans: Vec<Span>) -> Result<Option<i128>, Error> {
    spans.sort_unstable();
    let mut sum = 0_i128;
    for group in spans.chunk_by(|a, b| a.object == b.object) {
        let mut through = i64::MIN;
        for row in group {
            if row.source != group[0].source || row.bytes != group[0].bytes {
                return Ok(None);
            }
            let from = row.from.max(through);
            if row.to > from {
                let seconds = i128::from(row.to) - i128::from(from);
                sum = sum
                    .checked_add(seconds * i128::from(row.bytes))
                    .ok_or(Error::InvalidPeriod)?;
                through = row.to;
            }
        }
    }
    Ok(Some(sum))
}

#[test]
fn overlapping_references_share_storage_but_conflicting_versions_withhold_estimates() {
    let span = |from, to, version| Span {
        object: [1; 32],
        from,
        to,
        source: [version; 32],
        bytes: 10,
    };
    assert_eq!(
        total(vec![span(8, 15, 1), span(1, 10, 1), span(18, 20, 1)]).unwrap(),
        Some(160)
    );
    assert_eq!(total(vec![span(1, 3, 1), span(2, 4, 2)]).unwrap(), None);
}

fn parse_quantity(value: &str) -> Result<i128, Error> {
    value.parse().map_err(|_| Error::InvalidPeriod)
}
