use std::collections::{BTreeMap, BTreeSet};

use crab_metadata::capsule_protocol::{
    CapsuleRefHead, CapsuleTransactionRecord, CapsuleTransactionStatus, MAX_CAPSULE_REF_HEADS,
    RepositoryRoot, RootRecord, RootSnapshot, capsule_ref_name_key, load_root,
    materialize_visible_ref_heads,
};
use crab_read::{
    ReadError,
    capsule_protocol::{CapsuleReadLimits, open_view_from_committed_frontier},
};
use crab_storage::ETag;
use sqlx_core::{
    from_row::FromRow, query::query, query_as::query_as, query_scalar::query_scalar, row::Row,
};
use sqlx_postgres::PgRow;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{catalog::CatalogStore, integrity, repository::Repository};

use super::{
    Billing, Error,
    assets::matches_placement,
    payloads::{PayloadWriter, check_cancel, history},
    retirement_capture::RetirementCut,
    root_transitions::validate_successor,
};

const STEPS_PER_SWEEP: usize = 4;

pub(super) struct Projection {
    id: Uuid,
    initialized: bool,
    retirement_event: Option<Uuid>,
    git_sequence: i64,
    step: i64,
    root_digest: String,
    root_record: Vec<u8>,
    root_token: ETag,
}

struct Publication {
    activation: String,
    transaction_id: String,
    record: Vec<u8>,
    root_record: Vec<u8>,
    ref_count: i32,
}

struct RootReceipt {
    before_record: Vec<u8>,
    before_token: ETag,
    after_digest: String,
    after_record: Vec<u8>,
    after_token: ETag,
    prepared_sequence: Option<i64>,
    observed_sequence: Option<i64>,
}

struct Step {
    source: &'static str,
    git_sequence: i64,
    evidence: String,
    root: RootSnapshot,
    replacements: (Vec<String>, Vec<Vec<u8>>),
}

impl FromRow<'_, PgRow> for Projection {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            initialized: row.try_get("initialized")?,
            retirement_event: row.try_get("retirement_event")?,
            git_sequence: row.try_get("git_sequence")?,
            step: row.try_get("step")?,
            root_digest: row.try_get("root_digest")?,
            root_record: row.try_get("root_record")?,
            root_token: ETag {
                e_tag: row.try_get("provider_etag")?,
                version: row.try_get("provider_version")?,
            },
        })
    }
}

impl FromRow<'_, PgRow> for RootReceipt {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            before_record: row.try_get("before_record")?,
            before_token: ETag {
                e_tag: row.try_get("before_etag")?,
                version: row.try_get("before_version")?,
            },
            after_digest: row.try_get("after_digest")?,
            after_record: row.try_get("after_record")?,
            after_token: ETag {
                e_tag: row.try_get("provider_etag")?,
                version: row.try_get("provider_version")?,
            },
            prepared_sequence: row.try_get("prepared_sequence")?,
            observed_sequence: row.try_get("observed_sequence")?,
        })
    }
}

impl FromRow<'_, PgRow> for Publication {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            activation: row.try_get("activation")?,
            transaction_id: row.try_get("transaction_id")?,
            record: row.try_get("record")?,
            root_record: row.try_get("root_record")?,
            ref_count: row.try_get("ref_count")?,
        })
    }
}

impl Projection {
    pub(super) async fn load(
        billing: &Billing,
        catalog: &CatalogStore,
        repository: &Repository,
        organization: Uuid,
        retirement_event: Option<Uuid>,
    ) -> Result<Option<Self>, Error> {
        let mut tx = billing.pool.begin().await?;
        let projection = query_as::<_, Self>(
            "SELECT b.id, b.retirement_event, b.projected_step IS NOT NULL AS initialized,
                    COALESCE(b.projected_sequence, b.source_sequence) AS git_sequence,
                    COALESCE(b.projected_step, b.source_sequence) AS step,
                    COALESCE(b.projected_root_digest, b.root_digest) AS root_digest,
                    COALESCE(r.after_record, b.root_record) AS root_record,
                    CASE WHEN r.after_record IS NULL THEN COALESCE(capture.root_etag,i.root_etag,t.root_etag)
                        ELSE r.provider_etag END AS provider_etag,
                    CASE WHEN r.after_record IS NULL THEN COALESCE(capture.root_version,i.root_version,t.root_version)
                        ELSE r.provider_version END AS provider_version
             FROM crab_billing_payload_baselines b
             LEFT JOIN crab_billing_restoration_captures capture
               ON capture.payload_baseline=b.id AND b.projected_root_digest=b.root_digest
             LEFT JOIN crab_billing_repository_imports i
               ON i.payload_baseline=b.id AND b.projected_root_digest=b.root_digest
             LEFT JOIN crab_billing_repository_transfers t
               ON t.new_payload=b.id AND b.projected_root_digest=b.root_digest
             LEFT JOIN crab_billing_root_transitions r
               ON (r.repository, r.organization, r.ownership_epoch, r.placement_generation, r.after_digest) =
                  (b.repository, b.organization, b.ownership_epoch, b.placement_generation, b.projected_root_digest)
                  AND r.provider_last_modified_ms IS NOT NULL
             WHERE b.repository = $1 AND b.organization = $2 AND b.ownership_epoch = $3
               AND b.placement_generation = $4 AND b.provider_namespace = $5 AND b.prefix = $6
               AND b.completed_at IS NOT NULL AND b.retirement_event IS NOT DISTINCT FROM $7
               AND b.source_sequence IS NOT NULL
             FOR UPDATE OF b",
        )
        .bind(repository.id)
        .bind(organization)
        .bind(i64::from(repository.ownership_epoch))
        .bind(i64::try_from(repository.identity.placement_generation()).map_err(|_| Error::Reconcile)?)
        .bind(&catalog.root().provider_namespace)
        .bind(repository.layout.repo_prefix())
        .bind(retirement_event)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(projection) = &projection
            && !projection.initialized
        {
            query(
                "INSERT INTO crab_billing_payload_intervals (baseline, object_key, opened_sequence)
                 SELECT baseline, object_key, capture_sequence FROM crab_billing_payload_objects
                 WHERE baseline = $1 AND capture_sequence = $2",
            )
            .bind(projection.id)
            .bind(projection.step)
            .execute(&mut *tx)
            .await?;
            query("UPDATE crab_billing_payload_baselines SET projected_sequence = source_sequence,
                     projected_step = source_sequence, projected_root_digest = root_digest WHERE id = $1")
                .bind(projection.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(projection)
    }

    pub(super) async fn replay(
        mut self,
        billing: &Billing,
        catalog: &CatalogStore,
        repository: &Repository,
        cancellation: &CancellationToken,
        retired: Option<&RetirementCut>,
    ) -> Result<(), Error> {
        for _ in 0..STEPS_PER_SWEEP {
            check_cancel(cancellation)?;
            if let Some(cut) = retired {
                if self.git_sequence > cut.git {
                    return Err(Error::Reconcile);
                }
                if self.git_sequence == cut.git && self.root_digest == cut.root.record().digest() {
                    break;
                }
            }
            let sequence = self.step.checked_add(1).ok_or(Error::Reconcile)?;
            let next_git = self.git_sequence.checked_add(1).ok_or(Error::Reconcile)?;
            let publication = if retired.is_none_or(|cut| next_git <= cut.git) {
                self.publication(billing, next_git).await?
            } else {
                None
            };
            let transition = self.root_transition(billing).await?;
            if publication.is_none() && transition.is_none() {
                return Ok(());
            }

            let mut heads = Self::heads(billing, self.id).await?;
            let step = if let Some(receipt) = transition.as_ref()
                && receipt.prepared_sequence == Some(self.git_sequence)
                && receipt.observed_sequence == Some(self.git_sequence)
            {
                if publication
                    .as_ref()
                    .is_some_and(|git| git.root_record == self.root_record)
                {
                    return Err(Error::Reconcile);
                }
                self.root_step(receipt, &heads)?
            } else if let Some(publication) = publication {
                if publication.root_record != self.root_record {
                    return Err(Error::Reconcile);
                }
                let root = self
                    .previous_root(repository, transition.as_ref(), retired)
                    .await?;
                let replacements = publication
                    .apply(billing, repository, root.record().root(), &mut heads)
                    .await?;
                Step {
                    source: "git",
                    git_sequence: next_git,
                    evidence: publication.activation,
                    root,
                    replacements,
                }
            } else {
                return Err(Error::Reconcile);
            };
            if !self.stage(billing, sequence, &step).await? {
                return Ok(());
            }
            let layout = &repository.layout;
            let heads: Vec<_> = heads.into_values().collect();
            let view = open_view_from_committed_frontier(
                layout,
                step.root.clone(),
                &heads,
                CapsuleReadLimits {
                    max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                    max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
                },
            )
            .await?;
            let mut writer = PayloadWriter::new(
                billing,
                layout,
                cancellation,
                self.id,
                sequence,
                Some(self.step),
                self.retirement_event,
            );
            writer.current(&view).await?;
            for segment in history(layout, &view).await? {
                writer.historical(&segment).await?;
            }
            writer.flush().await?;
            check_cancel(cancellation)?;
            if retired.is_none() {
                let binding = catalog
                    .current_repository(repository.id)
                    .await
                    .map_err(Error::AssetCatalog)?;
                if !matches_placement(catalog, &binding, repository) {
                    return Err(Error::Reconcile);
                }
            }
            if !self.advance(billing, sequence, &step).await? {
                return Ok(());
            }
            self.step = sequence;
            self.git_sequence = step.git_sequence;
            self.root_digest = step.root.record().digest().to_owned();
            self.root_record = step.root.record().bytes().to_vec();
            self.root_token = step.root.etag().clone();
        }
        Ok(())
    }

    async fn root_transition(&self, billing: &Billing) -> Result<Option<RootReceipt>, Error> {
        let mut receipts: Vec<RootReceipt> = query_as(
            "SELECT r.before_record, r.before_etag, r.before_version, r.after_digest, r.after_record,
                    r.provider_etag, r.provider_version, r.prepared_sequence, r.observed_sequence
             FROM crab_billing_payload_baselines b
             JOIN crab_billing_root_transitions r
                ON (r.repository, r.organization, r.ownership_epoch, r.placement_generation) =
                   (b.repository, b.organization, b.ownership_epoch, b.placement_generation)
             WHERE b.id = $1 AND b.retirement_event IS NOT DISTINCT FROM $3 AND r.before_digest = $2
               AND r.provider_last_modified_ms IS NOT NULL LIMIT 2",
        ).bind(self.id).bind(&self.root_digest).bind(self.retirement_event).fetch_all(&billing.pool).await?;
        if receipts.len() > 1 {
            return Err(Error::Reconcile);
        }
        Ok(receipts.pop())
    }

    async fn previous_root(
        &self,
        repository: &Repository,
        transition: Option<&RootReceipt>,
        retired: Option<&RetirementCut>,
    ) -> Result<RootSnapshot, Error> {
        let token = if has_token(&self.root_token) {
            Some(&self.root_token)
        } else {
            transition
                .filter(|receipt| {
                    receipt.before_record == self.root_record && has_token(&receipt.before_token)
                })
                .map(|receipt| &receipt.before_token)
                .or_else(|| {
                    retired
                        .filter(|cut| cut.root.record().digest() == self.root_digest)
                        .map(|cut| cut.root.etag())
                })
        };
        let root = if let Some(token) = token {
            RootSnapshot::from_provider_observation(self.root_record.clone().into(), token.clone())
                .map_err(Error::PublicationRecord)?
        } else {
            load_root(&repository.layout)
                .await
                .map_err(ReadError::from)?
        };
        if root.record().digest() != self.root_digest
            || root.record().bytes().as_ref() != self.root_record
        {
            return Err(Error::Reconcile);
        }
        Ok(root)
    }

    fn root_step(
        &self,
        receipt: &RootReceipt,
        heads: &BTreeMap<String, CapsuleRefHead>,
    ) -> Result<Step, Error> {
        if receipt.before_record != self.root_record || !has_token(&receipt.after_token) {
            return Err(Error::Reconcile);
        }
        let before = RootRecord::decode(self.root_record.clone().into())
            .map_err(Error::PublicationRecord)?;
        let after = RootSnapshot::from_provider_observation(
            receipt.after_record.clone().into(),
            receipt.after_token.clone(),
        )
        .map_err(Error::PublicationRecord)?;
        let old = before.root();
        let new = after.record().root();
        validate_successor(&before, after.record())?;
        if before.digest() != self.root_digest
            || after.record().digest() != receipt.after_digest
            || new.head() != old.head()
        {
            return Err(Error::Reconcile);
        }
        // A root CAS can fold older ref positions while newer heads remain
        // live. Both roots must resolve the same refs at the fenced sequence.
        let heads: Vec<_> = heads.values().cloned().collect();
        let inactive = BTreeSet::new();
        let old_refs = materialize_visible_ref_heads(old, &heads, &inactive)
            .map_err(Error::PublicationRecord)?;
        let new_refs = materialize_visible_ref_heads(new, &heads, &inactive)
            .map_err(Error::PublicationRecord)?;
        if old_refs.refs != new_refs.refs || old_refs.peeled_refs != new_refs.peeled_refs {
            return Err(Error::Reconcile);
        }
        Ok(Step {
            source: "root",
            git_sequence: self.git_sequence,
            evidence: receipt.after_digest.clone(),
            root: after,
            replacements: (Vec::new(), Vec::new()),
        })
    }

    async fn stage(&self, billing: &Billing, sequence: i64, step: &Step) -> Result<bool, Error> {
        let mut tx = billing.pool.begin().await?;
        let open: Option<Uuid> = query_scalar(
            "SELECT id FROM crab_billing_payload_baselines
             WHERE id = $1 AND projected_step = $2 AND projected_sequence = $3
               AND projected_root_digest = $4 AND retirement_event IS NOT DISTINCT FROM $5 FOR UPDATE",
        )
        .bind(self.id)
        .bind(self.step)
        .bind(self.git_sequence)
        .bind(&self.root_digest)
        .bind(self.retirement_event)
        .fetch_optional(&mut *tx)
        .await?;
        if open.is_none() {
            return Ok(false);
        }
        // Unfinished object rows belong to one immutable event. A retry or
        // competing worker cannot finish an inventory from two sources.
        let saved = query(
            "INSERT INTO crab_billing_payload_steps AS saved
              (baseline, step, source, native_sequence, before_digest, after_digest, evidence_digest)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (baseline, step) DO UPDATE SET step = EXCLUDED.step
             WHERE NOT saved.applied
               AND (saved.source, saved.native_sequence, saved.before_digest, saved.after_digest, saved.evidence_digest)
                 = (EXCLUDED.source, EXCLUDED.native_sequence, EXCLUDED.before_digest, EXCLUDED.after_digest, EXCLUDED.evidence_digest)",
        ).bind(self.id).bind(sequence).bind(step.source).bind(step.git_sequence).bind(&self.root_digest)
         .bind(step.root.record().digest()).bind(&step.evidence).execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn publication(
        &self,
        billing: &Billing,
        sequence: i64,
    ) -> Result<Option<Publication>, Error> {
        Ok(query_as(
            "SELECT a.activation, p.transaction_id, a.record, f.root_record, f.ref_count
             FROM crab_billing_payload_baselines b
             JOIN crab_billing_git_publications p
               ON (p.repository, p.organization, p.ownership_epoch, p.placement_generation) =
                  (b.repository, b.organization, b.ownership_epoch, b.placement_generation)
             JOIN crab_billing_git_activations a ON (a.repository, a.sequence) = (p.repository, p.sequence)
             JOIN crab_billing_git_frontiers f
               ON (f.repository, f.organization, f.ownership_epoch, f.placement_generation, f.transaction_id, f.activation) =
                  (p.repository, p.organization, p.ownership_epoch, p.placement_generation, p.transaction_id, a.activation)
             WHERE b.id = $1 AND b.retirement_event IS NOT DISTINCT FROM $3 AND p.sequence = $2",
        ).bind(self.id).bind(sequence).bind(self.retirement_event).fetch_optional(&billing.pool).await?)
    }

    pub(super) async fn heads(
        billing: &Billing,
        baseline: Uuid,
    ) -> Result<BTreeMap<String, CapsuleRefHead>, Error> {
        let rows: Vec<(String, Vec<u8>)> = query_as(
            "SELECT ref_name, head_record FROM crab_billing_payload_replay_heads WHERE baseline = $1
             UNION ALL
             SELECT b.ref_name, b.head_record FROM crab_billing_payload_baseline_heads b WHERE b.baseline = $1
               AND NOT EXISTS (SELECT 1 FROM crab_billing_payload_replay_heads r
                               WHERE (r.baseline, r.ref_name) = (b.baseline, b.ref_name))
             LIMIT $2",
        ).bind(baseline).bind(MAX_CAPSULE_REF_HEADS as i64 + 1).fetch_all(&billing.pool).await?;
        if rows.len() > MAX_CAPSULE_REF_HEADS {
            return Err(Error::Reconcile);
        }
        rows.into_iter()
            .map(|(name, bytes)| {
                let head = decode_head(&name, &bytes)?;
                Ok((name, head))
            })
            .collect()
    }

    async fn advance(&self, billing: &Billing, sequence: i64, step: &Step) -> Result<bool, Error> {
        let mut tx = billing.pool.begin().await?;
        // Lock progress before publishing any interval or pruning staged
        // observations, so a second worker cannot append a partial replay.
        let claimed = query(
            "UPDATE crab_billing_payload_baselines
             SET projected_step = $3, projected_sequence = $4, projected_root_digest = $5
             WHERE id = $1 AND projected_step = $2 AND retirement_event IS NOT DISTINCT FROM $6",
        )
        .bind(self.id)
        .bind(self.step)
        .bind(sequence)
        .bind(step.git_sequence)
        .bind(step.root.record().digest())
        .bind(self.retirement_event)
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            return Ok(false);
        }
        apply_intervals(self.id, sequence, &mut tx).await?;
        query(
            "INSERT INTO crab_billing_payload_replay_heads (baseline, ref_name, head_record)
             SELECT $1::uuid, item.ref_name, item.head_record
             FROM UNNEST($2::text[], $3::bytea[]) AS item(ref_name, head_record)
             ON CONFLICT (baseline, ref_name) DO UPDATE SET head_record = EXCLUDED.head_record",
        )
        .bind(self.id)
        .bind(&step.replacements.0)
        .bind(&step.replacements.1)
        .execute(&mut *tx)
        .await?;
        let applied = query(
            "UPDATE crab_billing_payload_steps SET applied = true WHERE baseline = $1 AND step = $2
             AND evidence_digest = $3 AND NOT applied",
        )
        .bind(self.id)
        .bind(sequence)
        .bind(&step.evidence)
        .execute(&mut *tx)
        .await?;
        if applied.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        tx.commit().await?;
        Ok(true)
    }
}

fn has_token(token: &ETag) -> bool {
    token.e_tag.is_some()
        || token
            .version
            .as_deref()
            .is_some_and(|version| version != "null")
}

impl Publication {
    async fn apply(
        &self,
        billing: &Billing,
        repository: &Repository,
        root: &RepositoryRoot,
        heads: &mut BTreeMap<String, CapsuleRefHead>,
    ) -> Result<(Vec<String>, Vec<Vec<u8>>), Error> {
        let record =
            CapsuleTransactionRecord::decode(&self.record).map_err(Error::PublicationRecord)?;
        if record.status() != CapsuleTransactionStatus::Committed
            || record.activation_id() != self.activation
            || record.transaction_id() != self.transaction_id
        {
            return Err(Error::Reconcile);
        }
        let changes: Vec<(String, Vec<u8>)> = query_as(
            "SELECT ref_name, head_record FROM crab_billing_git_frontier_heads
             WHERE repository = $1 AND activation = $2 LIMIT $3",
        )
        .bind(repository.id)
        .bind(&self.activation)
        .bind(i64::from(self.ref_count) + 1)
        .fetch_all(&billing.pool)
        .await?;
        if changes.len() != self.ref_count as usize {
            return Err(Error::Reconcile);
        }
        let inactive = BTreeSet::new();
        let active = BTreeSet::from([self.activation.clone()]);
        changes
            .into_iter()
            .map(|(name, encoded)| {
                let prepared = decode_head(&name, &encoded)?;
                let after = prepared.visible(&active);
                if prepared.ref_epoch() != root.ref_epoch()
                    || prepared.prepared_activation_id() != Some(self.activation.as_str())
                    || after.transaction_id() != Some(self.transaction_id.as_str())
                {
                    return Err(Error::Reconcile);
                }
                let initial;
                let prior = if let Some(head) = heads.get(&name) {
                    head
                } else {
                    initial = CapsuleRefHead::from_root(
                        &name,
                        root.ref_epoch().to_owned(),
                        root.refs().get(&name).cloned(),
                        root.peeled_refs().get(&name).cloned(),
                    )
                    .map_err(Error::PublicationRecord)?;
                    &initial
                };
                let path = repository
                    .layout
                    .capsule_ref_head_path(&capsule_ref_name_key(&name));
                let before = crab_write::capsule_protocol::ref_state_at_checkpoint(
                    root,
                    &name,
                    prior.visible(&inactive).clone(),
                    &path,
                )
                .map_err(Error::PublicationFrontier)?;
                if prior.prepared_activation_id().is_some()
                    || prior.ref_epoch() != root.ref_epoch()
                    || &before != prepared.visible(&inactive)
                {
                    return Err(Error::Reconcile);
                }
                let next = prepared
                    .commit(after.clone())
                    .map_err(Error::PublicationRecord)?;
                let bytes = next.encode().map_err(Error::PublicationRecord)?.to_vec();
                heads.insert(name.clone(), next);
                Ok((name, bytes))
            })
            .collect()
    }
}

fn decode_head(name: &str, bytes: &[u8]) -> Result<CapsuleRefHead, Error> {
    let head = CapsuleRefHead::decode(bytes).map_err(Error::PublicationRecord)?;
    if head.ref_name() != name {
        return Err(Error::Reconcile);
    }
    Ok(head)
}

async fn apply_intervals(
    baseline: Uuid,
    sequence: i64,
    tx: &mut sqlx_postgres::PgConnection,
) -> Result<(), Error> {
    let changed_identity: bool = query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM crab_billing_payload_intervals i
            JOIN crab_billing_payload_objects first ON (first.baseline, first.capture_sequence, first.object_key)
                                                     = (i.baseline, i.opened_sequence, i.object_key)
            JOIN crab_billing_payload_objects next ON (next.baseline, next.object_key) = (i.baseline, i.object_key)
            WHERE i.baseline = $1 AND i.closed_sequence IS NULL AND next.capture_sequence = $2
              AND (first.family, first.payload_bytes, first.encoded_bytes, first.provider_etag,
                   first.provider_version, first.provider_last_modified_ms) IS DISTINCT FROM
                  (next.family, next.payload_bytes, next.encoded_bytes, next.provider_etag,
                   next.provider_version, next.provider_last_modified_ms))",
    ).bind(baseline).bind(sequence).fetch_one(&mut *tx).await?;
    if changed_identity {
        return Err(Error::Reconcile);
    }
    query(
        "UPDATE crab_billing_payload_intervals i SET closed_sequence = $2
         WHERE i.baseline = $1 AND i.closed_sequence IS NULL AND NOT EXISTS (
             SELECT 1 FROM crab_billing_payload_objects o
             WHERE (o.baseline, o.capture_sequence, o.object_key) = (i.baseline, $2, i.object_key))",
    ).bind(baseline).bind(sequence).execute(&mut *tx).await?;
    query(
        "INSERT INTO crab_billing_payload_intervals (baseline, object_key, opened_sequence)
         SELECT o.baseline, o.object_key, o.capture_sequence FROM crab_billing_payload_objects o
         WHERE o.baseline = $1 AND o.capture_sequence = $2 AND NOT EXISTS (
             SELECT 1 FROM crab_billing_payload_intervals i
             WHERE (i.baseline, i.object_key) = (o.baseline, o.object_key) AND i.closed_sequence IS NULL)",
    ).bind(baseline).bind(sequence).execute(&mut *tx).await?;
    // The frozen opening observation is sufficient for an object that stayed
    // retained. Discard only the exact duplicate from this completed capture.
    query(
        "DELETE FROM crab_billing_payload_objects o WHERE o.baseline = $1 AND o.capture_sequence = $2
         AND NOT EXISTS (SELECT 1 FROM crab_billing_payload_intervals i
                         WHERE (i.baseline, i.opened_sequence, i.object_key) = (o.baseline, o.capture_sequence, o.object_key))",
    ).bind(baseline).bind(sequence).execute(tx).await?;
    Ok(())
}
