use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::PgConnection;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    cells::{
        CellClient,
        billing::retention::{Change, Interval, Project, Writer},
        repository::{asset_retention, git_publication::BillingPosition},
    },
    repository::Repository,
    server::Server,
};

use super::{Billing, Error, assets::matches_placement, rating::Period};

mod restoration;
use restoration::Restoration;

const SOURCE_CLOCK_BOUNDS: &str = include_str!("source_clock_bounds.sql");

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    pub(crate) period_start: i64,
    audit_digest: String,
    scopes: Vec<Scope>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    repository: Uuid,
    ownership_epoch: i64,
    placement_generation: i64,
    payload_baseline: Uuid,
    asset_baseline: Uuid,
    payload_step: i64,
    payload_digest: String,
    asset_sequence: i64,
    asset_digest: Option<String>,
    asset_clocks: Vec<Clock>,
    retirement: Option<OwnershipCut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer: Option<OwnershipCut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restoration: Option<Restoration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_committed_at_ms: Option<i64>,
}

impl Scope {
    fn key(&self) -> (Uuid, i64, i64) {
        (
            self.repository,
            self.ownership_epoch,
            self.placement_generation,
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Clock {
    sequence: i64,
    receipt_digest: String,
    committed_at_ms: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnershipCut {
    event: Uuid,
    committed_at_ms: i64,
}

#[derive(Serialize)]
pub(crate) struct Coverage {
    pub(crate) period_start: i64,
    pub(crate) active_start: i64,
    pub(crate) active_end: i64,
    pub(crate) audit_digest: String,
    pub(crate) certified: bool,
}

struct Window {
    cells: std::sync::Arc<CellClient>,
    writer: Option<Writer>,
    payer: Uuid,
    start: i64,
    end: i64,
    approved_at_ms: i64,
}

impl Billing {
    pub(crate) async fn run_storage_coverage(&self, cancellation: &CancellationToken) {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            tokio::select! {
                () = cancellation.cancelled() => return,
                result = self.certify_storage_period() => {
                    if let Err(error) = result {
                        tracing::warn!(%error, "Retained-storage certification deferred");
                    }
                }
            }
        }
    }

    pub(crate) async fn approve_storage_coverage(
        &self,
        server: &Server,
        organization: Uuid,
        mut approval: Approval,
    ) -> Result<Coverage, Error> {
        let period = Period::at(
            OffsetDateTime::from_unix_timestamp(approval.period_start)
                .map_err(|_| Error::InvalidPeriod)?,
        )?;
        if period.start != approval.period_start || !valid_digest(&approval.audit_digest) {
            return Err(Error::InvalidPeriod);
        }
        approval.scopes.sort_by_key(Scope::key);
        for scope in &mut approval.scopes {
            scope.asset_clocks.sort_by_key(|clock| clock.sequence);
        }
        let manifest = serde_json::to_string(&approval).map_err(Error::StorageManifest)?;
        let prior: Option<bool> = query_scalar(
            "SELECT audit_digest=$3 AND manifest=$4::text::jsonb FROM crab_billing_storage_coverage
             WHERE organization=$1 AND period_start=$2",
        )
        .bind(organization)
        .bind(period.start)
        .bind(&approval.audit_digest)
        .bind(&manifest)
        .fetch_optional(&self.pool)
        .await?;
        if prior == Some(true) {
            return self
                .storage_coverage(organization, period.start)
                .await?
                .ok_or(Error::Reconcile);
        }
        let past_end: bool =
            query_scalar("SELECT $1::bigint <= EXTRACT(epoch FROM clock_timestamp())")
                .bind(period.end)
                .fetch_one(&self.pool)
                .await?;
        if !past_end {
            return Err(Error::Conflict);
        }
        let catalog = server.catalog().ok_or(Error::Reconcile)?;
        let (document, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        let required: BTreeSet<_> = document
            .repositories
            .iter()
            .filter(|record| record.organization_id() == Some(organization))
            .map(|record| {
                (
                    record.id,
                    i64::from(record.ownership_epoch),
                    i64::try_from(record.placement_generation),
                )
            })
            .map(|(repo, epoch, generation)| {
                Ok((repo, epoch, generation.map_err(|_| Error::Reconcile)?))
            })
            .collect::<Result<_, Error>>()?;
        let offered: BTreeSet<_> = approval
            .scopes
            .iter()
            .filter(|scope| scope.retirement.is_none())
            .map(Scope::key)
            .collect();
        if offered != required
            || approval.scopes.windows(2).any(|s| s[0].key() == s[1].key())
            || approval.scopes.iter().any(|scope| {
                scope
                    .restoration
                    .as_ref()
                    .is_some_and(|restored| restored.predecessor(scope, &approval.scopes).is_none())
            })
        {
            return Err(Error::Conflict);
        }
        if !self
            .replay_repository_lifecycle(&catalog, &document, organization)
            .await?
        {
            return Err(Error::Conflict);
        }
        // The independent audit attests historical inventory and clocks.
        // For a live scope also bind the offered prefix to a current native cut.
        for scope in approval
            .scopes
            .iter()
            .filter(|scope| scope.retirement.is_none())
        {
            self.verify_live_cut(server, scope).await?;
        }
        let (latest, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        if latest.version != document.version {
            return Err(Error::Conflict);
        }
        self.save_storage_approval(organization, period, &approval.audit_digest, &manifest)
            .await
    }

    async fn verify_live_cut(&self, server: &Server, scope: &Scope) -> Result<(), Error> {
        let catalog = server.catalog().ok_or(Error::Reconcile)?;
        let binding = catalog
            .current_repository(scope.repository)
            .await
            .map_err(Error::AssetCatalog)?;
        let repository = server
            .repositories
            .by_id(scope.repository)
            .ok_or(Error::Reconcile)?;
        if !matches_placement(&catalog, &binding, &repository) {
            return Err(Error::Reconcile);
        }
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let (git, root): (i64, String) = query_as(
            "SELECT projected_sequence, projected_root_digest FROM crab_billing_payload_baselines
             WHERE id = $1 AND repository = $2 AND projected_step = $3 AND retirement_event IS NULL",
        ).bind(scope.payload_baseline).bind(scope.repository).bind(scope.payload_step)
            .fetch_optional(&self.pool).await?.ok_or(Error::Conflict)?;
        if !native_heads_match(
            &cells,
            &repository,
            git,
            &root,
            scope.asset_sequence,
            scope.asset_digest.as_deref(),
        )
        .await?
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) async fn save_storage_approval(
        &self,
        payer: Uuid,
        period: Period,
        audit: &str,
        manifest: &str,
    ) -> Result<Coverage, Error> {
        let mut tx = self.pool.begin().await?;
        // Serialize approvals while allowing the certificate insert to check its
        // account foreign key before it releases the existing coverage row.
        let active: Option<(i64, i64)> = query_as(
            "SELECT GREATEST(activated_at,$2), LEAST(COALESCE(cancellation_at,$3),$3)
             FROM crab_billing_accounts WHERE organization=$1 AND payment_ready AND activated_at IS NOT NULL
               AND $3 <= EXTRACT(epoch FROM clock_timestamp()) FOR NO KEY UPDATE",
        )
        .bind(payer).bind(period.start).bind(period.end)
        .fetch_optional(&mut *tx).await?;
        let (active_start, active_end) = active.ok_or(Error::Conflict)?;
        if active_start >= active_end {
            return Err(Error::Conflict);
        }
        let prior: Option<(bool, bool, bool, String)> = query_as(
            "SELECT (period_end,active_start,active_end)=($3,$4,$5),
                    audit_digest=$6 AND manifest=$7::text::jsonb, certified_at IS NOT NULL, manifest::text
             FROM crab_billing_storage_coverage WHERE organization=$1 AND period_start=$2 FOR UPDATE",
        )
        .bind(payer).bind(period.start).bind(period.end).bind(active_start).bind(active_end)
        .bind(audit).bind(manifest).fetch_optional(&mut *tx).await?;
        let certified = if let Some((true, true, certified, _)) = &prior {
            *certified
        } else {
            if let Some((same_window, _, certified, previous)) = &prior {
                // A pre-migration audit or conflicting transfer clock can leave a
                // pending row that now fails certification. Only that row can be corrected.
                if !*same_window
                    || *certified
                    || source_clocks_fit(&mut tx, payer, previous).await?
                {
                    return Err(Error::Conflict);
                }
            }
            if !source_clocks_fit(&mut tx, payer, manifest).await? {
                return Err(Error::Conflict);
            }
            query(
                "INSERT INTO crab_billing_storage_coverage
                     (organization, period_start, period_end, active_start, active_end, audit_digest, manifest)
                 VALUES ($1,$2,$3,$4,$5,$6,$7::text::jsonb)
                 ON CONFLICT (organization,period_start) DO UPDATE SET
                    audit_digest=EXCLUDED.audit_digest, manifest=EXCLUDED.manifest,
                    approved_at=EXCLUDED.approved_at, retry_after=EXCLUDED.retry_after",
            )
            .bind(payer).bind(period.start).bind(period.end).bind(active_start).bind(active_end)
            .bind(audit).bind(manifest).execute(&mut *tx).await?;
            false
        };
        tx.commit().await?;
        Ok(Coverage {
            period_start: period.start,
            active_start,
            active_end,
            audit_digest: audit.to_owned(),
            certified,
        })
    }

    pub(crate) async fn storage_coverage(
        &self,
        payer: Uuid,
        start: i64,
    ) -> Result<Option<Coverage>, Error> {
        let saved: Option<(i64, i64, String, bool)> = query_as(
            "SELECT active_start, active_end, audit_digest, certified_at IS NOT NULL
             FROM crab_billing_storage_coverage WHERE organization=$1 AND period_start=$2",
        )
        .bind(payer)
        .bind(start)
        .fetch_optional(&self.pool)
        .await?;
        Ok(saved.map(
            |(active_start, active_end, audit_digest, certified)| Coverage {
                period_start: start,
                active_start,
                active_end,
                audit_digest,
                certified,
            },
        ))
    }

    pub(super) async fn certify_storage_period(&self) -> Result<(), Error> {
        let next: Option<(Uuid, i64)> = query_as(
            "UPDATE crab_billing_storage_coverage r SET retry_after=clock_timestamp()+interval '1 minute'
             WHERE (r.organization,r.period_start) = (
                 SELECT organization,period_start FROM crab_billing_storage_coverage
                 WHERE certified_at IS NULL AND retry_after <= clock_timestamp()
                 ORDER BY retry_after,period_start,organization LIMIT 1 FOR UPDATE SKIP LOCKED)
             RETURNING r.organization,r.period_start",
        ).fetch_optional(&self.pool).await?;
        let Some((organization, month)) = next else {
            return Ok(());
        };
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        type PeriodApproval = (Uuid, i64, i64, i64, i64, i64, String, String);
        let candidate: Option<PeriodApproval> = query_as(
            "SELECT r.organization, r.period_start, r.period_end, r.active_start, r.active_end,
                    floor(EXTRACT(epoch FROM r.approved_at)*1000)::bigint, r.audit_digest, r.manifest::text
             FROM crab_billing_storage_coverage r JOIN crab_billing_accounts a USING (organization)
             WHERE r.organization=$1 AND r.period_start=$2 AND r.certified_at IS NULL
               AND a.payment_ready AND a.activated_at IS NOT NULL
               AND r.active_start=GREATEST(a.activated_at,r.period_start)
               AND r.active_end=LEAST(COALESCE(a.cancellation_at,r.period_end),r.period_end)
             FOR UPDATE OF r SKIP LOCKED",
        ).bind(organization).bind(month).fetch_optional(&mut *tx).await?;
        let Some((payer, start, end, active_start, active_end, observed, audit, body)) = candidate
        else {
            return Ok(());
        };
        let manifest: Approval = serde_json::from_str(&body).map_err(Error::StorageManifest)?;
        if manifest.period_start != start || manifest.audit_digest != audit {
            return Err(Error::Reconcile);
        }
        if !source_clocks_fit(&mut tx, payer, &body).await? {
            return Err(Error::Reconcile);
        }
        // The review row lock serializes jobs. A generation also fences
        // delayed Cell commands from a worker whose transaction was lost.
        let writer = Writer {
            payer,
            period: start,
            id: Uuid::now_v7(),
        };
        let staging = super::write::<Project>(&self.cells, (writer, Change::Start))
            .await?
            .output;
        if staging {
            while !super::write::<Project>(&self.cells, (writer, Change::Clear))
                .await?
                .output
            {}
        }
        let window = Window {
            cells: self.cells.clone(),
            writer: staging.then_some(writer),
            payer,
            start: active_start,
            end: active_end,
            approved_at_ms: observed,
        };
        let mut proof = blake3::Hasher::new_derive_key("crab.billing.storage.v1");
        proof.update(payer.as_bytes());
        for number in [start, end, active_start, active_end] {
            proof.update(&number.to_be_bytes());
        }
        proof.update(body.as_bytes());
        verify_lifecycle_inventory(&mut tx, &window, &manifest.scopes).await?;
        for scope in &manifest.scopes {
            project_scope(&mut tx, &window, scope, &manifest.scopes, &mut proof).await?;
        }
        let (quantity, consistent) = super::close::retained_total(
            &self.cells,
            payer,
            active_start,
            active_end,
            window.writer.map(|w| w.id),
        )
        .await?;
        if !consistent {
            return Err(Error::Reconcile);
        }
        let c = crate::cells::billing::sources::Certificate {
            organization: payer,
            period_start: start,
            measured_through: end,
            active_start,
            active_end,
            quantity,
            evidence_digest: proof.finalize().to_hex().to_string(),
        };
        if !super::write::<Project>(&self.cells, (writer, Change::Publish(c)))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        query(
            "UPDATE crab_billing_storage_coverage SET certified_at=clock_timestamp()
               WHERE organization=$1 AND period_start=$2",
        )
        .bind(payer)
        .bind(start)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) async fn native_heads_match(
    cells: &CellClient,
    repository: &Repository,
    git: i64,
    root: &str,
    assets: i64,
    asset_digest: Option<&str>,
) -> Result<bool, Error> {
    let position = || cells.query::<BillingPosition>(repository.id, None, ());
    if position().await?.output != Some(git) {
        return Ok(false);
    }
    let observed = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .map_err(Error::PublicationRecord)?;
    if observed.record().digest() != root || position().await?.output != Some(git) {
        return Ok(false);
    }
    let current = cells
        .query::<asset_retention::List>(repository.id, None, assets)
        .await?
        .output;
    Ok(current.head == assets && current.anchor.as_deref() == asset_digest)
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn source_clocks_fit(
    connection: &mut PgConnection,
    payer: Uuid,
    body: &str,
) -> Result<bool, Error> {
    Ok(query_scalar(SOURCE_CLOCK_BOUNDS)
        .bind(payer)
        .bind(body)
        .fetch_one(connection)
        .await?)
}

async fn verify_lifecycle_inventory(
    tx: &mut PgConnection,
    window: &Window,
    scopes: &[Scope],
) -> Result<(), Error> {
    let changes: Vec<(Uuid, i64, Uuid, String)> = query_as(
        "SELECT repository, ownership_epoch, event, action FROM crab_billing_repository_lifecycle
         WHERE organization=$1 AND recorded_at_ms >= $2 AND recorded_at_ms <= $3",
    )
    .bind(window.payer)
    .bind(window.start * 1000)
    .bind(window.approved_at_ms)
    .fetch_all(tx)
    .await?;
    for (repository, epoch, event, action) in changes {
        if !scopes.iter().any(|scope| {
            scope.repository == repository
                && scope.ownership_epoch == epoch
                && match action.as_str() {
                    "deleted" | "transferred_out" => scope
                        .retirement
                        .as_ref()
                        .is_some_and(|cut| cut.event == event),
                    "restored" => scope
                        .restoration
                        .as_ref()
                        .is_some_and(|cut| cut.event == event),
                    "transferred_in" => scope
                        .transfer
                        .as_ref()
                        .is_some_and(|cut| cut.event == event),
                    _ => false,
                }
        }) {
            return Err(Error::Reconcile);
        }
    }
    Ok(())
}

async fn project_scope(
    tx: &mut PgConnection,
    window: &Window,
    scope: &Scope,
    scopes: &[Scope],
    proof: &mut blake3::Hasher,
) -> Result<(), Error> {
    let retired = scope.retirement.as_ref().map(|r| r.event);
    type ScopeBaselines = (String, i64, String, i64, Option<String>, Option<i64>);
    let baselines: Option<ScopeBaselines> = query_as(
        "SELECT p.provider_namespace,p.source_sequence,p.root_digest,a.head_sequence,a.head_digest,
                floor(EXTRACT(epoch FROM inception.verified_at)*1000)::bigint
         FROM crab_billing_payload_baselines p CROSS JOIN crab_billing_asset_baselines a
         JOIN crab_billing_asset_projections projection ON projection.baseline=a.id
         LEFT JOIN crab_billing_repository_inceptions inception ON inception.asset_baseline=a.id
         LEFT JOIN crab_billing_repository_imports imported ON imported.payload_baseline=p.id
         LEFT JOIN crab_billing_repository_transfers transferred ON transferred.new_payload=p.id AND transferred.new_asset=a.id
         LEFT JOIN crab_billing_repository_retirements witness ON witness.payload_baseline=p.id
         WHERE p.id=$1 AND a.id=$2 AND p.organization=$3 AND p.repository=$4
           AND p.ownership_epoch=$5 AND p.placement_generation=$6
           AND (a.organization,a.repository,a.ownership_epoch,a.placement_generation,a.provider_namespace,a.prefix)
                 = (p.organization,p.repository,p.ownership_epoch,p.placement_generation,p.provider_namespace,p.prefix)
           AND p.completed_at IS NOT NULL AND a.completed_at IS NOT NULL
           AND ((imported.payload_baseline IS NULL AND $12::bigint IS NULL)
               OR (imported.asset_baseline=a.id AND NOT $11 AND p.ownership_epoch=0 AND a.head_sequence=0
                   AND $12 >= imported.published_at_ms))
           AND transferred.event IS NOT DISTINCT FROM $13
           AND ((inception.repository IS NULL AND ($11 OR $12 IS NOT NULL OR $13::uuid IS NOT NULL
                                                OR GREATEST(p.completed_at,a.completed_at)<=to_timestamp($7)))
               OR (inception.repository=p.repository AND inception.organization=p.organization
                   AND inception.payload_baseline=p.id AND p.ownership_epoch=0 AND p.placement_generation=1
                   AND p.source_sequence=0 AND a.head_sequence=0
                   AND GREATEST(p.completed_at,a.completed_at)<=inception.verified_at
                   AND NOT EXISTS(SELECT 1 FROM crab_billing_payload_objects object
                                  WHERE object.baseline=p.id AND object.capture_sequence=0)
                   AND NOT EXISTS(SELECT 1 FROM crab_billing_asset_baseline_objects object WHERE object.baseline=a.id)
                   AND NOT EXISTS(SELECT 1 FROM crab_billing_asset_intervals i
                                  WHERE i.baseline=a.id AND i.opened_sequence=0)))
           AND p.source_sequence <= $8 AND p.projected_step >= $8
           AND a.head_sequence <= $9 AND projection.sequence >= $9
           AND ($10::uuid IS NULL OR (p.retirement_event=$10 AND a.retirement_event=$10
                     AND p.projected_step=$8 AND projection.sequence=$9
                     AND (witness.asset_baseline,witness.event,witness.git_sequence,witness.root_digest,witness.asset_sequence)=
                         (a.id,$10,p.projected_sequence,p.projected_root_digest,projection.sequence)
                     AND witness.asset_digest IS NOT DISTINCT FROM projection.digest))",
    ).bind(scope.payload_baseline).bind(scope.asset_baseline).bind(window.payer).bind(scope.repository)
     .bind(scope.ownership_epoch).bind(scope.placement_generation).bind(window.start)
     .bind(scope.payload_step).bind(scope.asset_sequence).bind(retired).bind(scope.restoration.is_some())
     .bind(scope.import_committed_at_ms).bind(scope.transfer.as_ref().map(|cut| cut.event)).fetch_optional(&mut *tx).await?;
    let Some((namespace, payload_base, root_digest, asset_base, asset_digest, inception)) =
        baselines
    else {
        return Err(Error::Reconcile);
    };
    let finish = if let Some(retired) = &scope.retirement {
        let transferred: Option<bool> = query_scalar(
            "SELECT action='transferred_out' FROM crab_billing_repository_lifecycle WHERE organization=$1 AND repository=$2
               AND ownership_epoch=$3 AND event=$4 AND action IN ('deleted','transferred_out')",
        ).bind(window.payer).bind(scope.repository).bind(scope.ownership_epoch).bind(retired.event)
          .fetch_optional(&mut *tx).await?;
        let transferred = transferred.ok_or(Error::Reconcile)?;
        if retired.committed_at_ms > window.approved_at_ms || retired.committed_at_ms <= 0 {
            return Err(Error::Reconcile);
        }
        if transferred {
            verify_transfer_clock(tx, window, scope, retired, false).await?;
        }
        retired.committed_at_ms
    } else {
        // A later deletion may be projected after this review, but a scope
        // already retired before approval requires an exact terminal witness.
        let retired_earlier: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_repository_lifecycle
             WHERE organization=$1 AND repository=$2 AND ownership_epoch=$3
               AND action IN ('deleted','transferred_out') AND recorded_at_ms <= $4)",
        )
        .bind(window.payer)
        .bind(scope.repository)
        .bind(scope.ownership_epoch)
        .bind(window.approved_at_ms)
        .fetch_one(&mut *tx)
        .await?;
        if retired_earlier {
            return Err(Error::Reconcile);
        }
        window.approved_at_ms
    };
    let payload = payload_clocks(&mut *tx, scope, payload_base, &root_digest, finish).await?;
    let assets = asset_clocks(&mut *tx, scope, asset_base, asset_digest, finish).await?;
    let restored_at = if let Some(restoration) = &scope.restoration {
        let previous = restoration
            .predecessor(scope, scopes)
            .ok_or(Error::Reconcile)?;
        Some(restoration.verify(tx, window, scope, previous).await?)
    } else {
        None
    };
    let transferred_at = if let Some(transfer) = &scope.transfer {
        if scope.restoration.is_some() || scope.import_committed_at_ms.is_some() {
            return Err(Error::Reconcile);
        }
        verify_transfer_clock(tx, window, scope, transfer, true).await?;
        Some(transfer.committed_at_ms)
    } else {
        None
    };
    for (kind, cut) in [
        (b"repository inception".as_slice(), inception),
        (b"repository transfer".as_slice(), transferred_at),
        (b"repository restoration".as_slice(), restored_at),
        (
            b"repository import".as_slice(),
            scope.import_committed_at_ms,
        ),
    ] {
        if let Some(at) = cut {
            if at <= 0
                || at > finish
                || payload
                    .values()
                    .chain(assets.values())
                    .any(|time| *time < at / 1000)
            {
                return Err(Error::Reconcile);
            }
            proof.update(kind);
            proof.update(&at.to_be_bytes());
        }
    }
    let placement_hash =
        blake3::derive_key("crab.billing.provider-placement.v1", namespace.as_bytes());
    let placement = Uuid::from_slice(&placement_hash[..16]).map_err(|_| Error::Reconcile)?;
    let end = (finish / 1000).min(window.end);
    let start = restored_at
        .or(transferred_at)
        .or(scope.import_committed_at_ms)
        .map_or(window.start, |at| window.start.max(at / 1000));
    project_intervals(
        &mut *tx,
        window,
        scope,
        placement,
        payload_base,
        &payload,
        start..end,
        false,
        proof,
    )
    .await?;
    project_intervals(
        &mut *tx,
        window,
        scope,
        placement,
        asset_base,
        &assets,
        start..end,
        true,
        proof,
    )
    .await
}

async fn verify_transfer_clock(
    tx: &mut PgConnection,
    window: &Window,
    scope: &Scope,
    cut: &OwnershipCut,
    incoming: bool,
) -> Result<(), Error> {
    // Both payers must use the same qualified boundary. Only period
    // certification commits it, so a failed audit cannot freeze the clock.
    let recorded = query(
        "UPDATE crab_billing_repository_transfers t SET committed_at_ms=$6
         FROM crab_billing_repository_lifecycle l
         WHERE t.event=$1 AND t.repository=$2 AND t.new_payload IS NOT NULL AND t.new_asset IS NOT NULL
           AND l.event=t.event AND l.organization=$3 AND l.repository=t.repository AND l.ownership_epoch=$4
           AND l.recorded_at_ms <= $6 AND $6 <= $7 AND $6 > 0
           AND (t.committed_at_ms IS NULL OR t.committed_at_ms=$6)
           AND (
             ($5 AND l.action='transferred_in'
                AND (t.destination,t.incoming_epoch,t.new_payload,t.new_asset)=($3,$4,$8,$9))
             OR (NOT $5 AND l.action='transferred_out'
                AND (t.source,t.outgoing_epoch,t.old_payload,t.old_asset)=($3,$4,$8,$9))
           )",
    ).bind(cut.event).bind(scope.repository).bind(window.payer).bind(scope.ownership_epoch).bind(incoming)
     .bind(cut.committed_at_ms).bind(window.approved_at_ms).bind(scope.payload_baseline).bind(scope.asset_baseline)
     .execute(tx).await?;
    if recorded.rows_affected() != 1 {
        return Err(Error::Reconcile);
    }
    Ok(())
}

async fn payload_clocks(
    tx: &mut PgConnection,
    scope: &Scope,
    base: i64,
    anchor: &str,
    finish: i64,
) -> Result<BTreeMap<i64, i64>, Error> {
    type PayloadClock = (i64, String, Option<i64>, Option<String>, Option<String>);
    let events: Vec<PayloadClock> = query_as(
        "SELECT step,evidence_digest,observed_at_ms,provider_etag,provider_version
         FROM crab_billing_applied_payload_clocks
         WHERE baseline=$1 AND step > $2 AND step <= $3 ORDER BY step",
    )
    .bind(scope.payload_baseline)
    .bind(base)
    .bind(scope.payload_step)
    .fetch_all(tx)
    .await?;
    let mut position = base;
    let mut latest = None;
    let mut previous = 0;
    let mut points = BTreeMap::new();
    for (step, digest, time, tag, version) in events {
        let time = time.ok_or(Error::Reconcile)?;
        position = position.checked_add(1).ok_or(Error::Reconcile)?;
        if step != position
            || time <= 0
            || time < previous
            || time > finish
            || !has_origin_token(tag.as_deref(), version.as_deref())
        {
            return Err(Error::Reconcile);
        }
        previous = time;
        latest = Some(digest);
        points.insert(step, time / 1000);
    }
    if position != scope.payload_step || latest.as_deref().unwrap_or(anchor) != scope.payload_digest
    {
        return Err(Error::Reconcile);
    }
    Ok(points)
}

async fn asset_clocks(
    tx: &mut PgConnection,
    scope: &Scope,
    base: i64,
    anchor: Option<String>,
    finish: i64,
) -> Result<BTreeMap<i64, i64>, Error> {
    let receipts: Vec<(i64, String)> = query_as(
        "SELECT sequence, digest FROM crab_billing_asset_receipts
         WHERE repository=$1 AND sequence > $2 AND sequence <= $3 ORDER BY sequence",
    )
    .bind(scope.repository)
    .bind(base)
    .bind(scope.asset_sequence)
    .fetch_all(tx)
    .await?;
    if receipts.len() != scope.asset_clocks.len() {
        return Err(Error::Reconcile);
    }
    let mut position = base;
    let mut latest = anchor;
    let mut previous = 0;
    let mut points = BTreeMap::new();
    for ((sequence, digest), clock) in receipts.into_iter().zip(&scope.asset_clocks) {
        position = position.checked_add(1).ok_or(Error::Reconcile)?;
        if position != sequence
            || sequence != clock.sequence
            || digest != clock.receipt_digest
            || clock.committed_at_ms <= 0
            || clock.committed_at_ms < previous
            || clock.committed_at_ms > finish
        {
            return Err(Error::Reconcile);
        }
        previous = clock.committed_at_ms;
        latest = Some(digest);
        points.insert(sequence, clock.committed_at_ms / 1000);
    }
    if position != scope.asset_sequence || latest != scope.asset_digest {
        return Err(Error::Reconcile);
    }
    Ok(points)
}

pub(super) fn has_origin_token(etag: Option<&str>, version: Option<&str>) -> bool {
    etag.is_some_and(|value| !value.is_empty() && !value.starts_with("W/"))
        || version.is_some_and(|value| !value.is_empty() && value != "null")
}

#[expect(
    clippy::too_many_arguments,
    reason = "one bounded projection binds the scope, clock and physical placement"
)]
async fn project_intervals(
    tx: &mut PgConnection,
    window: &Window,
    scope: &Scope,
    placement: Uuid,
    base: i64,
    clocks: &BTreeMap<i64, i64>,
    bounds: std::ops::Range<i64>,
    assets: bool,
    proof: &mut blake3::Hasher,
) -> Result<(), Error> {
    // A later closure may already be present in the shadow interval. It
    // belongs beyond this review's verified cut and contributes no boundary.
    let (baseline, through, sql) = if assets {
        (scope.asset_baseline, scope.asset_sequence,
         "SELECT i.reference, i.object_key, i.opened_sequence, i.closed_sequence,
                 o.encoded_bytes, o.provider_etag, o.provider_version
          FROM crab_billing_asset_intervals i JOIN crab_billing_asset_projected_objects o USING (baseline,object_key)
          WHERE i.baseline=$1 AND i.opened_sequence <= $2 AND ($3::text IS NULL OR
                (i.reference,i.opened_sequence) > ($3,$4)) ORDER BY i.reference,i.opened_sequence LIMIT 256")
    } else {
        (scope.payload_baseline, scope.payload_step,
         "SELECT i.object_key, i.object_key, i.opened_sequence, i.closed_sequence,
                 o.encoded_bytes, o.provider_etag, o.provider_version
          FROM crab_billing_payload_intervals i JOIN crab_billing_payload_objects o
               ON (i.baseline,i.object_key,i.opened_sequence)=(o.baseline,o.object_key,o.capture_sequence)
          WHERE i.baseline=$1 AND i.opened_sequence <= $2 AND ($3::text IS NULL OR
                (i.object_key,i.opened_sequence) > ($3,$4)) ORDER BY i.object_key,i.opened_sequence LIMIT 256")
    };
    let mut cursor = (None::<String>, 0i64);
    loop {
        type StorageInterval = (
            String,
            String,
            i64,
            Option<i64>,
            i64,
            Option<String>,
            Option<String>,
        );
        let page: Vec<StorageInterval> = query_as(sql)
            .bind(baseline)
            .bind(through)
            .bind(&cursor.0)
            .bind(cursor.1)
            .fetch_all(&mut *tx)
            .await?;
        if page.is_empty() {
            return Ok(());
        }
        let mut intervals = Vec::with_capacity(page.len());
        for (reference, key, opened, closed, bytes, etag, version) in page {
            cursor = (Some(reference), opened);
            let start = if opened == base {
                bounds.start
            } else {
                (*clocks.get(&opened).ok_or(Error::Reconcile)?).max(bounds.start)
            };
            let end = match closed.filter(|close| *close <= through) {
                Some(close) => (*clocks.get(&close).ok_or(Error::Reconcile)?).min(bounds.end),
                None => bounds.end,
            };
            if start >= end {
                continue;
            }
            if !has_origin_token(etag.as_deref(), version.as_deref()) {
                return Err(Error::Reconcile);
            }
            let object = blake3::hash(key.as_bytes()).to_hex().to_string();
            let (kind, token) = if let Some(version) = version
                .as_deref()
                .filter(|value| !value.is_empty() && *value != "null")
            {
                (b"version".as_slice(), version)
            } else {
                (b"etag".as_slice(), etag.as_deref().ok_or(Error::Reconcile)?)
            };
            let mut origin =
                blake3::Hasher::new_derive_key("crab.billing.immutable-storage-object.v1");
            origin.update(kind);
            origin.update(b"\0");
            origin.update(token.as_bytes());
            let identity = origin.finalize().to_hex().to_string();
            proof.update(baseline.as_bytes());
            proof.update(object.as_bytes());
            proof.update(identity.as_bytes());
            for number in [opened, start, end, bytes] {
                proof.update(&number.to_be_bytes());
            }
            intervals.push(Interval {
                repository: scope.repository,
                ownership_epoch: scope.ownership_epoch,
                placement,
                object_digest: object,
                retained_from: start,
                retained_until: Some(end),
                encoded_bytes: bytes,
                source_digest: identity,
            });
        }
        if let Some(writer) = window.writer
            && !intervals.is_empty()
            && !super::write::<Project>(&window.cells, (writer, Change::Append(intervals)))
                .await?
                .output
        {
            return Err(Error::Reconcile);
        }
    }
}
