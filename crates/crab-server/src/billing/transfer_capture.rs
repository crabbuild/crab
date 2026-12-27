use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use crab_storage::ETag;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar, row::Row};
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
    Billing, Error,
    assets::matches_placement,
    payloads::{check_cancel, frontier_digest},
    restoration_capture::verify_custody,
    retirement_capture::RetirementCut,
    storage_coverage::has_origin_token,
};

use super::lifecycle::Scope;
use crate::cells::billing::physical::{Completed, Phase, Target};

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
        let old: Option<(Uuid, Uuid)> = query_as(
            "SELECT p.id,a.id FROM crab_billing_payload_baselines p
             JOIN crab_billing_asset_baselines a USING (repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix)
             WHERE (p.repository,p.organization,p.ownership_epoch,p.placement_generation,p.provider_namespace,p.prefix)
                 =($1,$2,$3,$4,$5,$6)
               AND p.completed_at IS NOT NULL AND a.completed_at IS NOT NULL
               AND p.source_sequence IS NOT NULL AND p.retirement_event IS NULL AND a.retirement_event IS NULL",
        ).bind(repository.id).bind(source).bind(epoch).bind(generation).bind(provider)
         .bind(layout.repo_prefix()).fetch_optional(&self.pool).await?;
        let (old_payload, old_asset) = old.ok_or(Error::Conflict)?;
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let position = || cells.query::<BillingPosition>(repository.id, None, ());
        let git = position().await?.output.ok_or(Error::Reconcile)?;
        let root = load_root(layout).await.map_err(Error::PublicationRecord)?;
        let token = root.etag().clone();
        if !has_origin_token(token.e_tag.as_deref(), token.version.as_deref()) {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;
        let frontier = frontier_digest(&capture)?;
        let view = capture
            .metadata_view(CapsuleReadLimits {
                max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
            })
            .await?;
        let (names, heads): (Vec<String>, Vec<Vec<u8>>) = capture
            .committed_ref_heads()
            .map(|head| {
                let head = head?;
                Ok((
                    head.ref_name().to_owned(),
                    head.encode().map_err(Error::PublicationRecord)?.to_vec(),
                ))
            })
            .collect::<Result<_, Error>>()?;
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
        // Never replace a pin on retry. An earlier acceptance may have
        // committed even though its caller observed a timeout.
        let mut tx = self.pool.begin().await?;
        let prepared = query(
            "INSERT INTO crab_billing_repository_transfers
                (event,repository,source,destination,outgoing_epoch,incoming_epoch,placement_generation,provider_namespace,
                 prefix,old_payload,old_asset,git_sequence,root_record,view_digest,frontier_digest,
                 root_etag,root_version,ref_names,ref_records,asset_sequence,asset_digest,prepared_revision)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)
             ON CONFLICT DO NOTHING",
        ).bind(event).bind(repository.id).bind(source).bind(destination).bind(epoch).bind(next).bind(generation)
         .bind(provider).bind(layout.repo_prefix()).bind(old_payload).bind(old_asset).bind(git)
         .bind(view.root().bytes().as_ref()).bind(view.state_digest()).bind(&frontier)
         .bind(&token.e_tag).bind(&token.version).bind(&names).bind(&heads)
         .bind(sequence).bind(&assets.anchor)
         .bind(i64::try_from(revision).map_err(|_| Error::Reconcile)?).execute(&mut *tx).await?;
        if prepared.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        // Persist the recoverable intent before freezing the source. Never
        // publish until Cellar has atomically copied and fenced its claims.
        tx.commit().await?;
        let target = Target {
            organization: source,
            repository: repository.id,
            generation,
            epoch,
        };
        if let Err(error) = self
            .transfer_claims(event, target, destination, Phase::Prepare)
            .await
        {
            if matches!(error, Error::StorageLimit | Error::Conflict) {
                query("DELETE FROM crab_billing_repository_transfers WHERE event=$1 AND new_payload IS NULL")
                    .bind(event).execute(&self.pool).await?;
            }
            return Err(error);
        }
        Ok(event)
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
            let pending: Vec<(Uuid, Uuid, i64, Uuid, i64)> = query_as(
                "SELECT event,repository,prepared_revision,source,outgoing_epoch
                 FROM crab_billing_repository_transfers
                 WHERE source=ANY($1) AND prepared_revision<=$2 AND new_payload IS NULL
                   AND ($3::bigint IS NULL OR (prepared_revision,event)>($3,$4))
                 ORDER BY prepared_revision,event LIMIT 64",
            )
            .bind(replayed)
            .bind(through)
            .bind(cursor.map(|(rev, _)| rev))
            .bind(cursor.map(|(_, id)| id))
            .fetch_all(&self.pool)
            .await?;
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
            for (event, repository, prepared, _, _) in pending {
                cursor = Some((prepared, event));
                check_cancel(&server.cancellation)?;
                if departed.contains(&repository) {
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

                let mut tx = self.pool.begin().await?;
                let discarded: Option<(Uuid, i64, Uuid, i64)> = query_as(
                    "DELETE FROM crab_billing_repository_transfers
                     WHERE event=$1 AND new_payload IS NULL
                     RETURNING destination,placement_generation,source,outgoing_epoch",
                )
                .bind(event)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some((destination, generation, organization, epoch)) = discarded {
                    let target = Target {
                        organization,
                        repository,
                        generation,
                        epoch,
                    };
                    self.transfer_claims(event, target, destination, Phase::Discard)
                        .await?;
                }
                tx.commit().await?;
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
        let row = query(
            "SELECT t.source,t.outgoing_epoch,t.old_payload,t.old_asset,t.git_sequence,t.root_record,t.root_etag,t.root_version,
                    t.asset_sequence,t.asset_digest,t.new_payload,t.prepared_revision,t.ref_names,t.ref_records
             FROM crab_billing_repository_transfers t
             WHERE (t.event,t.repository,t.destination,t.incoming_epoch,t.placement_generation,t.provider_namespace,t.prefix)
                 = ($1,$2,$3,$4,$5,$6,$7)",
        ).bind(event).bind(record.id).bind(destination).bind(i64::from(cutover.epoch)).bind(generation)
         .bind(&catalog.root().provider_namespace).bind(layout.repo_prefix()).fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let source: Uuid = row.try_get("source")?;
        let target = Target {
            organization: source,
            repository: record.id,
            generation,
            epoch: row.try_get("outgoing_epoch")?,
        };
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
        let revision = row
            .try_get::<i64, _>("prepared_revision")?
            .checked_add(1)
            .ok_or(Error::Reconcile)?;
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
        if row.try_get::<Option<Uuid>, _>("new_payload")?.is_some() {
            // A crash can leave the inventory committed before the source
            // release. Retry only that gap, avoiding a write every poll.
            if !self.read::<Completed>(event).await? {
                self.transfer_claims(event, target, destination, Phase::Complete)
                    .await?;
            }
            return Ok(true);
        }
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(row.try_get::<i64, _>("outgoing_epoch")?)
            .map_err(|_| Error::Reconcile)?;
        outgoing.organization = Some(crate::catalog::OrganizationAccess {
            id: source,
            teams: Vec::new(),
        });
        let repo = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let raw: Vec<u8> = row.try_get("root_record")?;
        let root = RootSnapshot::from_provider_observation(
            raw.into(),
            ETag {
                e_tag: row.try_get("root_etag")?,
                version: row.try_get("root_version")?,
            },
        )
        .map_err(Error::PublicationRecord)?;
        let cut = RetirementCut {
            event,
            root,
            git: row.try_get("git_sequence")?,
            assets: row.try_get("asset_sequence")?,
            asset_digest: row.try_get("asset_digest")?,
        };
        self.replay_retired_cut(server, catalog, &repo, &cut, cancellation)
            .await?;
        check_cancel(cancellation)?;

        let old_payload: Uuid = row.try_get("old_payload")?;
        let old_asset: Uuid = row.try_get("old_asset")?;
        let mut tx = self.pool.begin().await?;
        super::lifecycle::lock_lifecycle(destination, &mut tx).await?;
        let new: Option<Uuid> = query_scalar(
            "SELECT new_payload FROM crab_billing_repository_transfers WHERE event=$1 FOR UPDATE",
        )
        .bind(event)
        .fetch_one(&mut *tx)
        .await?;
        if new.is_some() {
            return Ok(true);
        }
        if !cut
            .record_verified(self, &mut tx, old_payload, old_asset)
            .await?
        {
            return Ok(false);
        }
        let old_step: i64 =
            query_scalar("SELECT projected_step FROM crab_billing_payload_baselines WHERE id=$1")
                .bind(old_payload)
                .fetch_one(&mut *tx)
                .await?;
        let payload = Uuid::now_v7();
        let asset = Uuid::now_v7();
        let retirement = self
            .lifecycle(Scope::Epoch(
                destination,
                record.id,
                i64::from(cutover.epoch),
            ))
            .await?
            .rows
            .into_iter()
            .filter(|r| r.outgoing())
            .min_by_key(|r| r.revision)
            .map(|r| r.event);
        query(
            "WITH payload AS (
                INSERT INTO crab_billing_payload_baselines
                    (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                     root_digest,view_digest,source_sequence,root_record,frontier_digest,completed_at,
                     projected_sequence,projected_step,projected_root_digest,retirement_event)
                SELECT $1,repository,destination,incoming_epoch,placement_generation,provider_namespace,prefix,
                    $4,view_digest,git_sequence,root_record,frontier_digest,statement_timestamp(),
                    git_sequence,git_sequence,$4,$5 FROM crab_billing_repository_transfers WHERE event=$3
                RETURNING id
             )
                INSERT INTO crab_billing_asset_baselines
                    (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                     head_sequence,head_digest,completed_at,retirement_event)
                SELECT $2,repository,destination,incoming_epoch,placement_generation,provider_namespace,prefix,
                    asset_sequence,asset_digest,statement_timestamp(),$5 FROM crab_billing_repository_transfers WHERE event=$3
             ",
        ).bind(payload).bind(asset).bind(event).bind(cut.root.record().digest()).bind(retirement)
         .execute(&mut *tx).await?;

        let names: Vec<String> = row.try_get("ref_names")?;
        let records: Vec<Vec<u8>> = row.try_get("ref_records")?;
        if names.len() != records.len() {
            return Err(Error::Reconcile);
        }
        self.save_heads(
            payload,
            crate::cells::billing::payload::INITIAL,
            names.into_iter().zip(records).collect(),
        )
        .await?;
        let fork = (old_payload, old_step, payload, cut.git);
        if !super::write::<crate::cells::billing::payload::Fork>(&self.cells, fork)
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        let fork = (old_asset, asset, (cut.assets, cut.asset_digest.clone()));
        if !super::write::<crate::cells::billing::assets::Fork>(&self.cells, fork)
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        let identical: bool = query_scalar(include_str!("storage_coverage/restored_inventory.sql"))
            .bind(old_payload)
            .bind(old_asset)
            .bind(payload)
            .bind(asset)
            .bind(old_step)
            .bind(cut.assets)
            .bind(0_i64)
            .bind(event)
            .bind(&cut.asset_digest)
            .fetch_one(&mut *tx)
            .await?;
        if !identical {
            return Err(Error::Reconcile);
        }
        verify_custody(self, &layout, payload, asset, cut.git).await?;
        query("UPDATE crab_billing_repository_transfers SET new_payload=$2,new_asset=$3 WHERE event=$1")
            .bind(event).bind(payload).bind(asset).execute(&mut *tx).await?;
        tx.commit().await?;
        self.transfer_claims(event, target, destination, Phase::Complete)
            .await?;
        if let Some(live) = server.repositories.by_id(record.id)
            && retirement.is_none()
            && cutover.epoch == record.ownership_epoch
            && matches_placement(catalog, record, &live)
        {
            self.project_asset_retention(catalog, &live, None).await?;
        }
        Ok(true)
    }
}
