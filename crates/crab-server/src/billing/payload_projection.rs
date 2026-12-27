use std::collections::{BTreeMap, BTreeSet};

use crab_metadata::capsule_protocol::{
    CapsuleRefHead, CapsuleTransactionRecord, CapsuleTransactionStatus, RepositoryRoot, RootRecord,
    RootSnapshot, load_root, materialize_ref_tips,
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

use crate::cells::billing::{
    physical::Target,
    roots::{Find, Lookup},
};
use crate::{catalog::CatalogStore, integrity, repository::Repository};

use super::{
    Billing, Error,
    assets::matches_placement,
    payloads::{PayloadWriter, check_cancel, history},
    publication::Publication,
    retirement_capture::RetirementCut,
    root_transitions::validate_successor,
};

const STEPS_PER_SWEEP: usize = 4;

pub(super) struct Projection {
    scope: Target,
    id: Uuid,
    initialized: bool,
    retirement_event: Option<Uuid>,
    git_sequence: i64,
    step: i64,
    root_digest: String,
    root_record: Vec<u8>,
    root_token: ETag,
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
            scope: Target {
                repository: row.try_get("repository")?,
                organization: row.try_get("organization")?,
                epoch: row.try_get("ownership_epoch")?,
                generation: row.try_get("placement_generation")?,
            },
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

impl Projection {
    pub(super) async fn load(
        billing: &Billing,
        catalog: &CatalogStore,
        repository: &Repository,
        organization: Uuid,
        retirement_event: Option<Uuid>,
    ) -> Result<Option<Self>, Error> {
        let mut tx = billing.pool.begin().await?;
        let mut projection = query_as::<_, Self>(
            "SELECT b.repository,b.organization,b.ownership_epoch,b.placement_generation,b.id, b.retirement_event, b.projected_step IS NOT NULL AS initialized,
                    COALESCE(b.projected_sequence, b.source_sequence) AS git_sequence,
                    COALESCE(b.projected_step, b.source_sequence) AS step,
                    COALESCE(b.projected_root_digest, b.root_digest) AS root_digest,
                    b.root_record,COALESCE(capture.root_etag,i.root_etag,t.root_etag) AS provider_etag,
                    COALESCE(capture.root_version,i.root_version,t.root_version) AS provider_version
             FROM crab_billing_payload_baselines b
             LEFT JOIN crab_billing_restoration_captures capture
               ON capture.payload_baseline=b.id AND b.projected_root_digest=b.root_digest
             LEFT JOIN crab_billing_repository_imports i
               ON i.payload_baseline=b.id AND b.projected_root_digest=b.root_digest
             LEFT JOIN crab_billing_repository_transfers t
               ON t.new_payload=b.id AND b.projected_root_digest=b.root_digest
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
        if let Some(p) = &mut projection
            && p.initialized
            && let Some(receipt) = billing
                .read::<Lookup>((p.scope, Find::After(p.root_digest.clone())))
                .await?
            && let Some(observed) = receipt.observation
        {
            p.root_record = billing
                .root_bytes(
                    p.scope.repository,
                    &p.root_digest,
                    receipt.proposal.after_size,
                )
                .await?;
            p.root_token = ETag {
                e_tag: observed.provider_etag,
                version: observed.provider_version,
            };
        }
        if let Some(projection) = &projection
            && !projection.initialized
        {
            billing
                .publish_payload(projection.id, None, projection.step)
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

            let mut heads = Self::heads(billing, self.id, self.step).await?;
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
            } else if let Some(mut publication) = publication {
                if publication.root_record != self.root_record {
                    return Err(Error::Reconcile);
                }
                let root = self
                    .previous_root(repository, transition.as_ref(), retired)
                    .await?;
                let replacements = publication
                    .apply(repository, root.record().root(), &mut heads)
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
        let Some(r) = billing
            .read::<Lookup>((self.scope, Find::Successor(self.root_digest.clone())))
            .await?
        else {
            return Ok(None);
        };
        let p = r.proposal;
        let o = r.observation.ok_or(Error::Reconcile)?;
        let before_record = billing
            .root_bytes(self.scope.repository, &p.before, p.before_size)
            .await?;
        let after_record = billing
            .root_bytes(self.scope.repository, &p.after, p.after_size)
            .await?;
        Ok(Some(RootReceipt {
            before_record,
            after_record,
            after_digest: p.after,
            before_token: ETag {
                e_tag: p.etag,
                version: p.version,
            },
            after_token: ETag {
                e_tag: o.provider_etag,
                version: o.provider_version,
            },
            prepared_sequence: o.prepared,
            observed_sequence: o.observed,
        }))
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
        let old_refs =
            materialize_ref_tips(old, &heads, &inactive).map_err(Error::PublicationRecord)?;
        let new_refs =
            materialize_ref_tips(new, &heads, &inactive).map_err(Error::PublicationRecord)?;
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
        let receipt = crate::cells::billing::payload::Step {
            step: sequence,
            source: step.source.into(),
            native_sequence: step.git_sequence,
            before_digest: self.root_digest.clone(),
            after_digest: step.root.record().digest().to_owned(),
            evidence_digest: step.evidence.clone(),
        };
        if !super::write::<crate::cells::billing::payload::Begin>(
            &billing.cells,
            (self.id, receipt),
        )
        .await?
        .output
        {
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
        let scope:Option<(Uuid,Uuid,i64,i64)>=query_as("SELECT repository,organization,ownership_epoch,placement_generation
            FROM crab_billing_payload_baselines WHERE id=$1 AND retirement_event IS NOT DISTINCT FROM $2")
            .bind(self.id).bind(self.retirement_event).fetch_optional(&billing.pool).await?;
        let Some((repo, org, epoch, generation)) = scope else {
            return Ok(None);
        };
        let Some(publication) = billing.publication(repo, sequence).await? else {
            return Ok(None);
        };
        if publication.owner != (org, epoch, generation) {
            return Ok(None);
        }
        Ok(Some(publication))
    }

    pub(super) async fn heads(
        billing: &Billing,
        baseline: Uuid,
        through: i64,
    ) -> Result<BTreeMap<String, CapsuleRefHead>, Error> {
        let rows = billing.payload_heads(baseline, through).await?;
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

        let heads = step
            .replacements
            .0
            .iter()
            .cloned()
            .zip(step.replacements.1.iter().cloned())
            .collect();
        billing.save_heads(self.id, sequence, heads).await?;
        // Publish the Cell before making the corresponding inventory step
        // readable. A lost commit acknowledgement reuses the same cut.
        billing
            .publish_payload(self.id, Some(self.step), sequence)
            .await?;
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
        &mut self,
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
        let changes = std::mem::take(&mut self.heads);
        let inactive = BTreeSet::new();
        let active = BTreeSet::from([self.activation.clone()]);
        let mut updated = Vec::with_capacity(changes.len());
        for (name, encoded) in changes {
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
            let before = prior
                .visible(&inactive)
                .clone()
                .linked_base(&repository.layout, root, &name)
                .await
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
            updated.push((name, bytes));
        }
        Ok(updated.into_iter().unzip())
    }
}

fn decode_head(name: &str, bytes: &[u8]) -> Result<CapsuleRefHead, Error> {
    let head = CapsuleRefHead::decode(bytes).map_err(Error::PublicationRecord)?;
    if head.ref_name() != name {
        return Err(Error::Reconcile);
    }
    Ok(head)
}
