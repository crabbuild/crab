use crate::cells::billing::inventory::{Origin, Range};
use crate::cells::billing::{assets, payload};
use serde::Serialize;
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
        let mut live = BTreeMap::new();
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
            let target = super::capacity::target(&repository)?;
            live.insert(
                record.id,
                (target, repository.layout.repo_prefix().to_owned()),
            );
        }
        let mut exits = history
            .rows
            .iter()
            .filter(|e| e.outgoing() && e.committed_ms.unwrap_or(e.recorded_at_ms) / 1000 > start)
            .map(|e| ((e.repository, e.ownership_epoch), e.event))
            .collect::<BTreeMap<_, _>>();
        let mut spans = Vec::new();
        for h in self.inventories(Range::Payer(organization)).await? {
            let t = h.scope;
            let events = history.epoch(t.repository, t.epoch);
            let outgoing = events.iter().find(|e| e.outgoing());
            let until = outgoing.map_or(through, |e| {
                through.min(e.committed_ms.unwrap_or(e.recorded_at_ms) / 1000)
            });
            if until <= start && outgoing.is_some() {
                continue;
            }
            let Some((g, a)) = h.complete() else { continue };
            let Some(pos) = &g.projected else { continue };
            let Some((sequence, _)) = self.read::<assets::Position>(a.id).await? else {
                return Ok(None);
            };
            if let Some(exit) = outgoing {
                if !h.sealed
                    || h.retired != Some(exit.event)
                    || exits.remove(&(t.repository, t.epoch)) != Some(exit.event)
                {
                    return Ok(None);
                }
            } else {
                let Some((expected, prefix)) = live.remove(&t.repository) else {
                    return Ok(None);
                };
                if h.retired.is_some()
                    || !h.matches(expected, &catalog.root().provider_namespace, &prefix)
                    || self
                        .read::<payload::Pending>((t, pos.sequence, pos.digest.clone()))
                        .await?
                    || self.read::<assets::Tail>(t.repository).await?.0 > sequence
                {
                    return Ok(None);
                }
            }
            let entry = events.iter().find(|e| !e.outgoing());
            let since = match (entry, h.origin) {
                (Some(e), Origin::Restored(_)) if e.action == "restored" => {
                    e.committed_ms.unwrap_or(e.recorded_at_ms) / 1000
                }
                (Some(e), Origin::Transferred(id))
                    if e.action == "transferred_in" && e.event == id =>
                {
                    e.committed_ms.unwrap_or(e.recorded_at_ms) / 1000
                }
                (None, Origin::Empty(ms)) if g.sequence == 0 && a.head.0 == 0 => ms / 1000,
                (None, Origin::Imported(Some(ms))) => ms / 1000,
                (None, Origin::Scan) if g.completed.max(a.completed) <= Some(start * 1000) => start,
                _ => return Ok(None),
            }
            .max(start);
            if since >= until {
                continue;
            }
            for (asset, id, base, tip) in [
                (false, g.id, g.sequence, pos.step),
                (true, a.id, a.head.0, sequence),
            ] {
                let times: BTreeMap<i64, i64> = if asset {
                    super::assets::clocks(&self.cells, t.repository, base, tip)
                        .await?
                        .into_iter()
                        .map(|c| (c.sequence, c.observed_by_ms))
                        .collect()
                } else {
                    super::payloads::clocks(&self.cells, t, id, base, tip)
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
                        hash.update(&(h.provider.len() as u64).to_le_bytes())
                            .update(h.provider.as_bytes())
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
        if !live.is_empty()
            || !exits.is_empty()
            || self
                .read::<crate::cells::billing::lifecycle::Head>(organization)
                .await?
                != history.cursor
        {
            return Ok(None);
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
