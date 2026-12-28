//! Copy one consistent ledger while PostgreSQL remains the billing authority.

use crate::cells::billing::{
    ImportEgress, Ticket, checkout,
    custody::{ImportUploads, Imported},
    meter, webhooks,
};
use futures_util::TryStreamExt;
use sqlx_core::{query::query, query_as::query_as, sql_str::AssertSqlSafe};
use uuid::Uuid;

use super::{Billing, Error, write};
use crate::cells::{
    Address, CellClient,
    billing::ledger::{self, Manifest, Part},
};

// Preserve microseconds at the paid boundary, including sub-millisecond
// checkpoints on either side of midnight in the old ledger.
const ATTEMPTS: &str = "SELECT (to_jsonb(d) || jsonb_build_object(
    'checkpoint_us',(extract(epoch FROM d.checkpointed_at)*1000000)::bigint,
    'waived_us',(extract(epoch FROM d.waived_at)*1000000)::bigint))::text
    FROM crab_billing_deliveries d ORDER BY attempt";

struct Import<'a> {
    cells: &'a CellClient,
    page: Vec<Part>,
    size: usize,
    hash: blake3::Hasher,
    manifest: Manifest,
}

impl Import<'_> {
    async fn row(&mut self, relation: &str, key: &str, mut payload: &str) -> Result<(), Error> {
        // Binary Git records and transfer manifests can exceed one Cell call.
        // Never parse ledger JSON through f64: byte-seconds can have 38 digits.
        let overhead = relation.len() + key.len() + 8;
        if overhead > ledger::BYTES / 2 {
            return Err(Error::Config("billing primary key exceeds Cell limits"));
        }
        self.manifest.rows += 1;
        self.manifest.bytes += i64::try_from(payload.len()).map_err(|_| Error::InvalidPeriod)?;
        let mut part = 0;
        while !payload.is_empty() {
            let end = payload.floor_char_boundary(ledger::BYTES - overhead);
            let (prefix, rest) = payload.split_at(end);
            let item = Part {
                relation: relation.to_owned(),
                key: key.to_owned(),
                part,
                payload: prefix.to_owned(),
            };
            if self.page.len() == ledger::PAGE || self.size + item.size() > ledger::BYTES {
                self.flush().await?;
            }
            self.size += item.size();
            item.hash(&mut self.hash);
            self.page.push(item);
            part += 1;
            payload = rest;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        if self.page.is_empty() {
            return Ok(());
        }
        let mut digest = blake3::Hasher::new();
        for part in &self.page {
            part.hash(&mut digest);
        }
        let count = self.page.len();
        let generation = self.manifest.generation;
        let offset = self.manifest.parts;
        let input = (generation, offset, std::mem::take(&mut self.page));
        let commit = write::<ledger::Append>(self.cells, input).await?;
        let read = self
            .cells
            .query::<ledger::Verify>(
                Address::Billing,
                Some(commit.receipt),
                (generation, offset, count),
            )
            .await?;
        if read.output != digest.finalize().to_hex().as_str() {
            return Err(Error::Reconcile);
        }
        self.manifest.parts += count as i64;
        self.size = 0;
        Ok(())
    }
}

impl Billing {
    // Drain older writers before the one-time copy. The last page and the
    // readiness marker commit together. An interrupted copy can start over.
    pub(super) async fn import_traffic(&self, receipt: crate::cells::Receipt) -> Result<(), Error> {
        let queue = self
            .cells
            .query::<webhooks::InspectQueue>(Address::Billing, Some(receipt), ())
            .await?
            .output;
        if !queue.checkout_ready {
            let mut cursor: Option<Uuid> = None;
            loop {
                let rows=query_as::<_,(Uuid,Uuid,Uuid,i64,Option<String>,Option<String>,bool,Option<i64>)>(
                    "SELECT organization,authorizing_actor,setup_attempt,created_at,stripe_customer,checkout_session,payment_ready,
                     CASE WHEN NOT payment_ready AND checkout_session IS NOT NULL AND isfinite(setup_refresh_after)
                          THEN ceil(extract(epoch FROM setup_refresh_after)*1000)::bigint END
                     FROM crab_billing_accounts WHERE $1::uuid IS NULL OR organization>$1
                     ORDER BY organization LIMIT $2"
                ).bind(cursor).bind(webhooks::PAGE as i64).fetch_all(&self.pool).await?;
                cursor = rows.last().map(|r| r.0);
                let last = rows.len() < webhooks::PAGE;
                let page = rows
                    .into_iter()
                    .map(
                        |(
                            organization,
                            actor,
                            attempt,
                            created,
                            customer,
                            session,
                            ready,
                            refresh,
                        )| {
                            (
                                checkout::Setup {
                                    organization,
                                    actor,
                                    attempt,
                                    created,
                                    customer,
                                    session,
                                    ready,
                                },
                                refresh,
                            )
                        },
                    )
                    .collect();
                write::<checkout::Import>(&self.cells, page).await?;
                if last {
                    break;
                }
            }
        }
        if !queue.service_ready {
            self.import_service().await?;
        }
        if !queue.meter_ready {
            self.import_meter().await?;
        }
        use crate::cells::billing::{history, publication};
        let inventory = self.read::<publication::Imported>(()).await?;
        let jobs = self.read::<history::Imported>(()).await?;
        if !inventory {
            self.import_inventory().await?;
        }
        if !jobs {
            self.import_history().await?;
        }
        if !inventory || !jobs {
            write::<publication::FinishImport>(&self.cells, ()).await?;
        }
        if queue.imported {
            return Ok(());
        }
        self.import_uploads().await?;
        let mut payer: Option<Uuid> = None;
        loop {
            let rows = query_as::<_, (Uuid, i64, i64, i64)>(
                "SELECT organization,bytes_per_second,epoch_second,reserved_bytes
                 FROM crab_billing_egress WHERE $1::uuid IS NULL OR organization>$1
                 ORDER BY organization LIMIT $2",
            )
            .bind(payer)
            .bind(webhooks::PAGE as i64)
            .fetch_all(&self.pool)
            .await?;
            let last = rows.len() < webhooks::PAGE;
            payer = rows.last().map(|row| row.0);
            if !rows.is_empty() {
                write::<ImportEgress>(&self.cells, rows).await?;
            }
            if last {
                break;
            }
        }
        let mut cursor: Option<String> = None;
        loop {
            let rows = query_as::<_, (String, String, String, i64, i64, i64, bool)>(
                "SELECT event, kind, stripe_object, event_created_at,
                        floor(extract(epoch FROM received_at)*1000)::bigint,
                        ceil(extract(epoch FROM retry_after)*1000)::bigint, processed
                   FROM crab_billing_webhooks WHERE $1::text IS NULL OR event>$1
                  ORDER BY event LIMIT $2",
            )
            .bind(&cursor)
            .bind(webhooks::PAGE as i64)
            .fetch_all(&self.pool)
            .await?;
            let last = rows.len() < webhooks::PAGE;
            cursor = rows.last().map(|row| row.0.clone());
            let page = rows
                .into_iter()
                .map(|(id, kind, object, created, received, retry, done)| {
                    (
                        webhooks::Event {
                            id,
                            kind,
                            object,
                            created,
                        },
                        received,
                        retry,
                        done,
                    )
                })
                .collect();
            super::write::<webhooks::Import>(&self.cells, page).await?;
            if last {
                return Ok(());
            }
        }
    }

    async fn import_assets(
        &self,
        baseline: Uuid,
        head: crate::cells::billing::assets::Cursor,
        projected: bool,
        completed: bool,
    ) -> Result<(), Error> {
        use crate::cells::billing::assets::{Interval, Metadata};
        let sql = if projected {
            "SELECT i.reference,i.object_key,i.opened_sequence,i.closed_sequence,o.sha256,o.encoded_bytes,
                o.provider_etag,o.provider_version,o.provider_last_modified_ms
             FROM crab_billing_asset_intervals i JOIN crab_billing_asset_projected_objects o USING(baseline,object_key)
             WHERE i.baseline=$1 AND ($2::text IS NULL OR (i.reference,i.opened_sequence)>($2,$3))
             ORDER BY i.reference,i.opened_sequence LIMIT 128"
        } else {
            "SELECT i.reference,i.object_key,$3::bigint,NULL::bigint,o.sha256,o.encoded_bytes,
                o.provider_etag,o.provider_version,o.provider_last_modified_ms
             FROM crab_billing_asset_baseline_references i JOIN crab_billing_asset_baseline_objects o USING(baseline,object_key)
             WHERE i.baseline=$1 AND ($2::text IS NULL OR i.reference>$2)
             ORDER BY i.reference LIMIT 128"
        };
        let mut after = None::<String>;
        let mut sequence = head.0;
        loop {
            type Row = (
                String,
                String,
                i64,
                Option<i64>,
                String,
                i64,
                Option<String>,
                Option<String>,
                i64,
            );
            let rows: Vec<Row> = query_as(sql)
                .bind(baseline)
                .bind(&after)
                .bind(sequence)
                .fetch_all(&self.pool)
                .await?;
            let done = rows.len() < 128;
            let mut page = Vec::with_capacity(rows.len());
            for (
                reference,
                object_key,
                opened_sequence,
                closed_sequence,
                sha256,
                encoded_bytes,
                provider_etag,
                provider_version,
                provider_last_modified_ms,
            ) in rows
            {
                after = Some(reference.clone());
                sequence = opened_sequence;
                let metadata = Metadata {
                    sha256,
                    encoded_bytes,
                    provider_etag,
                    provider_version,
                    provider_last_modified_ms,
                };
                page.push(Interval {
                    reference,
                    object_key,
                    opened_sequence,
                    closed_sequence,
                    metadata,
                });
            }
            self.save_assets(baseline, page, (done && completed).then(|| head.clone()))
                .await?;
            if done {
                return Ok(());
            }
        }
    }

    async fn import_payloads(&self) -> Result<(), Error> {
        use crate::cells::billing::payload::{Import, Metadata, Object};
        use sqlx_core::row::Row;
        let mut baselines =
            query("SELECT id,projected_step FROM crab_billing_payload_baselines ORDER BY id")
                .fetch(&self.pool);
        while let Some(b) = baselines.try_next().await? {
            let id: Uuid = b.try_get("id")?;
            let step: Option<i64> = b.try_get("projected_step")?;
            let mut steps=query("SELECT step,source,native_sequence,before_digest,after_digest,evidence_digest,applied
                FROM crab_billing_payload_steps WHERE baseline=$1 ORDER BY step").bind(id).fetch(&self.pool);
            while let Some(row) = steps.try_next().await? {
                use crate::cells::billing::payload::{Begin, Step};
                let receipt = Step {
                    step: row.try_get("step")?,
                    source: row.try_get("source")?,
                    native_sequence: row.try_get("native_sequence")?,
                    before_digest: row.try_get("before_digest")?,
                    after_digest: row.try_get("after_digest")?,
                    evidence_digest: row.try_get("evidence_digest")?,
                };
                if row.try_get::<bool, _>("applied")? != step.is_some_and(|n| receipt.step <= n)
                    || !write::<Begin>(&self.cells, (id, receipt)).await?.output
                {
                    return Err(Error::Reconcile);
                }
            }

            let mut heads=query_as::<_,(String,Vec<u8>,i64)>("SELECT ref_name,head_record,-1::bigint FROM crab_billing_payload_baseline_heads WHERE baseline=$1
                UNION ALL SELECT ref_name,head_record,$2::bigint FROM crab_billing_payload_replay_heads WHERE baseline=$1").bind(id).bind(step).fetch(&self.pool);
            while let Some((name, record, at)) = heads.try_next().await? {
                self.save_heads(id, at, vec![(name, record)]).await?;
            }

            let mut cursor = (None::<String>, 0_i64);
            loop {
                let rows=query("SELECT o.object_key,o.capture_sequence,o.family,o.payload_bytes,o.encoded_bytes,
                    o.provider_etag,o.provider_version,o.provider_last_modified_ms,i.opened_sequence,i.closed_sequence
                    FROM crab_billing_payload_objects o LEFT JOIN crab_billing_payload_intervals i
                      ON (i.baseline,i.object_key,i.opened_sequence)=(o.baseline,o.object_key,o.capture_sequence)
                    WHERE o.baseline=$1 AND ($2::text IS NULL OR (o.object_key,o.capture_sequence)>($2,$3))
                    ORDER BY o.object_key,o.capture_sequence LIMIT 128").bind(id).bind(&cursor.0).bind(cursor.1).fetch_all(&self.pool).await?;
                let done = rows.len() < 128;
                let mut page = Vec::with_capacity(rows.len());
                for r in rows {
                    let object_key: String = r.try_get("object_key")?;
                    let opened = r.try_get("capture_sequence")?;
                    let closed: Option<i64> = r.try_get("closed_sequence")?;
                    let visible: Option<i64> = r.try_get("opened_sequence")?;
                    if visible.is_some() != step.is_some_and(|n| opened <= n) || closed > step {
                        return Err(Error::Reconcile);
                    }
                    cursor = (Some(object_key.clone()), opened);
                    let metadata = Metadata {
                        family: r.try_get("family")?,
                        payload: r.try_get("payload_bytes")?,
                        encoded: r.try_get("encoded_bytes")?,
                        etag: r.try_get("provider_etag")?,
                        version: r.try_get("provider_version")?,
                        modified_ms: r.try_get("provider_last_modified_ms")?,
                    };
                    page.push(Object {
                        object_key,
                        opened,
                        closed,
                        metadata,
                    });
                }
                if !write::<Import>(&self.cells, (id, step, page, done))
                    .await?
                    .output
                {
                    return Err(Error::Reconcile);
                }
                if done {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn import_inventory(&self) -> Result<(), Error> {
        use crate::cells::billing::publication as git;
        use sqlx_core::row::Row;
        // Old writers are drained at cutover. Replaying an interrupted copy
        // must compare every part and must not replace a newer observation.
        let mut frontiers=query("SELECT repository,activation,organization,ownership_epoch,placement_generation,
            transaction_id,root_digest,root_record,ref_count FROM crab_billing_git_frontiers ORDER BY repository,activation").fetch(&self.pool);
        while let Some(row) = frontiers.try_next().await? {
            let repository = row.try_get("repository")?;
            let activation: String = row.try_get("activation")?;
            let identity = git::Identity {
                repository,
                organization: row.try_get("organization")?,
                epoch: row.try_get("ownership_epoch")?,
                generation: row.try_get("placement_generation")?,
                transaction: row.try_get("transaction_id")?,
                root: row.try_get("root_digest")?,
            };
            let mut capture = super::publication::Capture::new(self, identity, activation.clone());
            capture
                .append(row.try_get::<&[u8], _>("root_record")?)
                .await?;
            let mut heads = query_as::<_, (String, Vec<u8>)>(
                "SELECT ref_name,head_record FROM crab_billing_git_frontier_heads
                WHERE repository=$1 AND activation=$2 ORDER BY ref_name COLLATE \"C\"",
            )
            .bind(repository)
            .bind(activation)
            .fetch(&self.pool);
            let mut count = 0;
            while let Some((name, bytes)) = heads.try_next().await? {
                if crab_metadata::capsule_protocol::CapsuleRefHead::decode(&bytes)
                    .map_err(Error::PublicationRecord)?
                    .ref_name()
                    != name
                {
                    return Err(Error::Reconcile);
                }
                capture.append(&bytes).await?;
                count += 1;
            }
            if count != row.try_get::<i32, _>("ref_count")? {
                return Err(Error::Reconcile);
            }
            capture.seal(i64::from(count)).await?;
        }
        drop(frontiers);
        let mut rows=query("SELECT p.*,a.activation,a.record,a.provider_version,a.provider_etag,
            a.provider_last_modified_ms,a.marker_last_modified_ms FROM crab_billing_git_publications p
            LEFT JOIN crab_billing_git_activations a USING(repository,sequence) ORDER BY p.repository,p.sequence").fetch(&self.pool);
        while let Some(row) = rows.try_next().await? {
            let identity = git::Identity {
                repository: row.try_get("repository")?,
                organization: row.try_get("organization")?,
                epoch: row.try_get("ownership_epoch")?,
                generation: row.try_get("placement_generation")?,
                transaction: row.try_get("transaction_id")?,
                root: row.try_get("base_root")?,
            };
            let receipt = git::Receipt {
                identity,
                sequence: row.try_get("sequence")?,
                acknowledged_ms: row.try_get("acknowledged_at_ms")?,
                run_hash: row.try_get("run_hash")?,
                run_size: row.try_get("run_size")?,
            };
            let observation =
                if let Some(activation) = row.try_get::<Option<String>, _>("activation")? {
                    Some(git::Observation {
                        activation,
                        record: row.try_get("record")?,
                        version: row.try_get("provider_version")?,
                        etag: row.try_get("provider_etag")?,
                        modified_ms: row.try_get("provider_last_modified_ms")?,
                        marker_ms: row.try_get("marker_last_modified_ms")?,
                    })
                } else {
                    None
                };
            self.save_publication(receipt, observation).await?;
        }
        use crate::cells::billing::assets::{Capture, Evidence};
        use crate::cells::repository::asset_retention::Receipt;
        let mut rows = query(
            "SELECT repository,sequence,digest,receipt::text,observed_by_ms
            FROM crab_billing_asset_receipts ORDER BY repository,sequence",
        )
        .fetch(&self.pool);
        while let Some(row) = rows.try_next().await? {
            let receipt: Receipt = serde_json::from_str(row.try_get("receipt")?)
                .map_err(Error::AssetReceiptEncoding)?;
            let sequence = row.try_get("sequence")?;
            let digest: String = row.try_get("digest")?;
            if receipt.sequence != sequence || receipt.digest()? != digest {
                return Err(Error::Reconcile);
            }
            let e = Evidence {
                sequence,
                digest,
                receipt: serde_json::to_value(&receipt).map_err(Error::AssetReceiptEncoding)?,
                observed_ms: Some(row.try_get("observed_by_ms")?),
            };
            if !write::<Capture>(
                &self.cells,
                (row.try_get("repository")?, receipt.previous, vec![e]),
            )
            .await?
            .output
            {
                return Err(Error::Reconcile);
            }
        }
        let mut projections=query("SELECT a.id,coalesce(p.sequence,a.head_sequence) AS sequence,coalesce(p.digest,a.head_digest) AS digest,
            p.baseline IS NOT NULL AS projected,a.completed_at IS NOT NULL AS completed
            FROM crab_billing_asset_baselines a LEFT JOIN crab_billing_asset_projections p ON p.baseline=a.id ORDER BY a.id").fetch(&self.pool);
        while let Some(row) = projections.try_next().await? {
            let cursor = (row.try_get("sequence")?, row.try_get("digest")?);
            self.import_assets(
                row.try_get("id")?,
                cursor,
                row.try_get("projected")?,
                row.try_get("completed")?,
            )
            .await?;
        }
        use crate::cells::billing::{physical::Target, roots};
        let mut roots=query("SELECT repository,organization,ownership_epoch,placement_generation,before_digest,after_digest,
            before_record,after_record,before_etag,before_version,prepared_sequence,observed_sequence,
            provider_etag,provider_version,provider_last_modified_ms,recovered,superseded_at IS NOT NULL AS superseded
            FROM crab_billing_root_transitions ORDER BY repository,ownership_epoch,placement_generation,after_digest").fetch(&self.pool);
        while let Some(row) = roots.try_next().await? {
            let scope = Target {
                repository: row.try_get("repository")?,
                organization: row.try_get("organization")?,
                epoch: row.try_get("ownership_epoch")?,
                generation: row.try_get("placement_generation")?,
            };
            let before: &[u8] = row.try_get("before_record")?;
            let after: &[u8] = row.try_get("after_record")?;
            let proposal = roots::Proposal {
                scope,
                before: row.try_get("before_digest")?,
                after: row.try_get("after_digest")?,
                before_size: before.len() as i64,
                after_size: after.len() as i64,
                etag: row.try_get("before_etag")?,
                version: row.try_get("before_version")?,
            };
            let observation =
                if let Some(observed_at_ms) = row.try_get("provider_last_modified_ms")? {
                    Some(roots::Observation {
                        observed_at_ms,
                        prepared: row.try_get("prepared_sequence")?,
                        observed: row.try_get("observed_sequence")?,
                        provider_etag: row.try_get("provider_etag")?,
                        provider_version: row.try_get("provider_version")?,
                        recovered: row.try_get("recovered")?,
                    })
                } else {
                    None
                };
            let receipt = roots::Receipt {
                proposal,
                observation,
                superseded: row.try_get("superseded")?,
            };
            self.prepare_root(receipt, before, after).await?;
        }
        self.import_payloads().await?;
        Ok(())
    }

    async fn import_history(&self) -> Result<(), Error> {
        use crate::cells::billing::history;
        // Round the old grace and retry boundaries up to a Cellar millisecond.
        // A resumed sweep must never reclaim bytes earlier than its old deadline.
        let mut jobs=query_as::<_,(Uuid,String)>("SELECT repository,json_build_object(
            'job',json_build_object('organization',organization,'epoch',ownership_epoch,'placement',placement_generation,
                'before',before_digest,'fence',fence_id,'expires_at',expires_at,'keep_last',keep_last,'entered',entered_digest,
                'retired',retired_digest,'released',released_digest),
            'created_us',(extract(epoch FROM created_at)*1000000)::bigint,'state',state,
            'pruned_ms',ceil(extract(epoch FROM captures_pruned_at)*1000)::bigint,'reclamation',reclamation::text,
            'finished_ms',ceil(extract(epoch FROM sweep_finished_at)*1000)::bigint,
            'retry_ms',CASE WHEN isfinite(reclaim_retry_at) THEN ceil(extract(epoch FROM reclaim_retry_at)*1000)::bigint
                WHEN reclaim_retry_at>now() THEN 9223372036854775807 ELSE 0 END,
            'reclaimed_ms',ceil(extract(epoch FROM reclaimed_at)*1000)::bigint)::text
            FROM crab_billing_history_retirements ORDER BY repository,before_digest").fetch(&self.pool);
        while let Some((repo, encoded)) = jobs.try_next().await? {
            let record = serde_json::from_str(&encoded).map_err(Error::HistorySweepPlan)?;
            if !write::<history::Update>(&self.cells, (repo, history::Change::Import(record)))
                .await?
                .output
            {
                return Err(Error::Reconcile);
            }
        }
        Ok(())
    }

    async fn import_meter(&self) -> Result<(), Error> {
        use meter::Page;
        let paused = sqlx_core::query_scalar::query_scalar(
            "SELECT collection_paused FROM crab_billing_merchant",
        )
        .fetch_one(&self.pool)
        .await?;
        write::<meter::Import>(&self.cells, Page::Hold(paused)).await?;
        self.import_rows("SELECT json_build_array(p.organization,a.stripe_customer,p.coverage_digest,
            to_jsonb(p)||jsonb_build_object('stored_byte_seconds',p.stored_byte_seconds::text),
            CASE WHEN p.collection_retry_after='infinity' THEN 9223372036854775807
                 WHEN p.collection_retry_after='-infinity' THEN 0 ELSE floor(extract(epoch FROM p.collection_retry_after)*1000)::bigint END)::text
            FROM crab_billing_periods p JOIN crab_billing_accounts a USING(organization)
            WHERE p.coverage_digest IS NOT NULL ORDER BY p.organization,p.period_start",Page::Seals).await?;
        self.import_rows(ATTEMPTS, Page::Attempts).await?;
        self.import_rows(
            "SELECT json_build_array(organization,to_jsonb(r))::text
            FROM crab_billing_retained_objects r
            ORDER BY organization,placement,object_digest,repository,ownership_epoch,retained_from",
            Page::Retained,
        )
        .await?;
        self.import_rows(
            "SELECT to_jsonb(s)::text FROM crab_billing_native_storage s
             ORDER BY organization,period_start,repository,ownership_epoch,placement_generation",
            Page::Samples,
        )
        .await?;
        self.import_rows("SELECT json_build_array(organization,delivery_frozen_through)::text FROM crab_billing_accounts
             WHERE delivery_frozen_through IS NOT NULL ORDER BY organization",Page::Frozen).await?;
        self.import_rows("SELECT (to_jsonb(d) || jsonb_build_object('frozen',d.frozen_at IS NOT NULL,
            'certified',d.frozen_at IS NOT NULL AND EXISTS(SELECT 1 FROM crab_billing_period_sources s
             WHERE s.organization=d.organization AND s.period_start=d.period_start AND s.source='delivery')))::text
             FROM crab_billing_delivery_coverage d ORDER BY d.organization,d.period_start",Page::Reviews).await?;
        self.import_rows("SELECT json_build_array(s.source,to_jsonb(s)||jsonb_build_object('quantity',s.quantity::text),
            s.quarantined_at IS NOT NULL,EXISTS(SELECT 1 FROM crab_billing_periods p
            WHERE p.organization=s.organization AND p.period_start=s.period_start AND p.coverage_digest IS NOT NULL))::text
            FROM crab_billing_period_sources s WHERE s.source='delivery' OR EXISTS(
              SELECT 1 FROM crab_billing_storage_coverage r WHERE r.organization=s.organization AND r.period_start=s.period_start
              AND (r.period_end,r.active_start,r.active_end)=(s.measured_through,s.active_start,s.active_end) AND r.certified_at IS NOT NULL)
            ORDER BY s.organization,s.period_start,s.source",Page::Sources).await?;
        self.import_rows("SELECT json_build_array(json_build_object('payer',organization,'period',period_start,
            'invoice',stripe_invoice,'total',invoice_total_cents,'status',invoice_status,'next',next_payment_at,
            'issue',payment_issue,'issue_at',payment_issue_at),floor(extract(epoch FROM invoice_refresh_after)*1000)::bigint)::text
            FROM crab_billing_periods WHERE invoice_status IS NOT NULL ORDER BY organization,period_start",Page::Payments).await?;
        self.import_rows("SELECT json_build_object('note',n.stripe_credit_note,'invoice',n.stripe_invoice,
            'amount',n.amount_cents,'created',n.created_at,'voided',n.voided,'links',coalesce((
              SELECT json_agg(json_build_array(r.stripe_refund,r.amount_cents) ORDER BY r.stripe_refund)
              FROM crab_billing_credit_note_refunds r WHERE r.stripe_credit_note=n.stripe_credit_note),'[]'::json))::text
            FROM crab_billing_credit_notes n ORDER BY n.stripe_credit_note",Page::Notes).await?;
        self.import_rows("SELECT json_build_object('id',a.stripe_adjustment,'invoice',a.stripe_invoice,
            'payment',a.stripe_invoice_payment,'charge',a.stripe_charge,'kind',a.kind,'amount',a.amount_cents,
            'created',a.created_at,'status',a.status,'balances',coalesce((
              SELECT json_agg(json_build_object('id',b.stripe_balance_transaction,'currency',b.currency,
                'amount',b.amount,'fee',b.fee,'net',b.net) ORDER BY b.stripe_balance_transaction)
              FROM crab_billing_dispute_balance_transactions b WHERE b.stripe_dispute=a.stripe_adjustment),'[]'::json))::text
            FROM crab_billing_payment_adjustments a ORDER BY a.stripe_adjustment",Page::Adjustments).await?;
        self.import_rows("SELECT json_build_array(organization,object_key,repository,placement_generation,encoded_bytes,sweep_digest)::text
            FROM crab_billing_storage_claims ORDER BY organization,object_key,repository,placement_generation",Page::Claims).await?;
        self.import_rows(
            "SELECT json_build_array(organization,storage_max_bytes,storage_reserved_bytes)::text
            FROM crab_billing_accounts ORDER BY organization",
            Page::Limits,
        )
        .await?;
        self.import_rows("SELECT json_build_array(event,repository,placement_generation,source,destination,outgoing_epoch,
            CASE WHEN new_payload IS NULL THEN 'prepared' ELSE 'completed' END)::text
            FROM crab_billing_repository_transfers ORDER BY event",Page::Transfers).await?;
        self.import_rows("SELECT json_build_array(organization,repository,ownership_epoch,action,event,catalog_revision,recorded_at_ms,observed_by_ms)::text
            FROM crab_billing_repository_lifecycle ORDER BY organization,repository,ownership_epoch,action",Page::Lifecycle).await?;
        self.import_rows("SELECT json_build_array(organization,cursor)::text FROM crab_billing_catalog_cursors ORDER BY organization",Page::Cursors).await?;
        self.import_rows("SELECT json_build_array(repository,placement_generation,object_key,
            (extract(epoch FROM protected_at)*1000000)::bigint,
            CASE WHEN expiry_retry_at='-infinity' THEN 0 ELSE ceil(extract(epoch FROM expiry_retry_at)*1000)::bigint END)::text
            FROM crab_billing_lfs_upload_protection ORDER BY repository,placement_generation,object_key",Page::Protections).await?;
        self.import_rows("SELECT json_build_array(event,committed_at_ms)::text FROM crab_billing_repository_transfers
            WHERE committed_at_ms IS NOT NULL ORDER BY event",Page::TransferClocks).await?;
        // Each manifest can occupy the full management request allowance.
        let mut reviews=sqlx_core::query_scalar::query_scalar::<_,String>(
            "SELECT json_build_object('organization',organization,'period',period_start,'period_end',period_end,
             'active_start',active_start,'active_end',active_end,'audit',audit_digest,'manifest',manifest,
             'approved_ms',floor(extract(epoch FROM approved_at)*1000)::bigint,
             'retry_ms',CASE WHEN retry_after='-infinity' THEN 0 ELSE ceil(extract(epoch FROM retry_after)*1000)::bigint END,
             'certified',certified_at IS NOT NULL)::text FROM crab_billing_storage_coverage ORDER BY organization,period_start"
        ).fetch(&self.pool);
        while let Some(raw) = reviews.try_next().await? {
            let r = serde_json::from_str(&raw).map_err(Error::MeterImport)?;
            write::<meter::Import>(&self.cells, Page::StorageReviews(vec![r])).await?;
        }
        write::<meter::Import>(&self.cells, Page::Finish).await?;
        Ok(())
    }

    async fn import_rows<T: serde::de::DeserializeOwned>(
        &self,
        sql: &'static str,
        page: fn(Vec<T>) -> meter::Page,
    ) -> Result<(), Error> {
        let mut rows = sqlx_core::query_scalar::query_scalar::<_, String>(sql).fetch(&self.pool);
        let mut items = Vec::new();
        while let Some(row) = rows.try_next().await? {
            items.push(serde_json::from_str(&row).map_err(Error::MeterImport)?);
            if items.len() == webhooks::PAGE {
                write::<meter::Import>(&self.cells, page(std::mem::take(&mut items))).await?;
            }
        }
        if !items.is_empty() {
            write::<meter::Import>(&self.cells, page(items)).await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn seed_attempts(&self) {
        self.import_rows(ATTEMPTS, meter::Page::Fixture)
            .await
            .unwrap();
    }

    async fn import_uploads(&self) -> Result<(), Error> {
        // Parent policies and sessions must be durable before importing a
        // ticket. Keep one bounded page in memory, including recovery history.
        let mut rows = query_as::<_, (Uuid, i32, i64)>(
            "SELECT organization,max_concurrent,staging_bytes FROM crab_billing_upload_limits",
        )
        .fetch(&self.pool);
        let mut page = Vec::new();
        while let Some((payer, slots, limit)) = rows.try_next().await? {
            page.push(Imported::Limits(payer, slots, limit));
            if page.len() == 128 {
                write::<ImportUploads>(&self.cells, std::mem::take(&mut page)).await?;
            }
        }
        let mut rows = query_as::<_, (Uuid, Uuid, Uuid, i64, bool)>(
            "SELECT upload,organization,repository,initiated,closing FROM crab_billing_multipart",
        )
        .fetch(&self.pool);
        while let Some((parent, payer, repo, started, closing)) = rows.try_next().await? {
            page.push(Imported::Session(parent, payer, repo, started, closing));
            if page.len() == 128 {
                write::<ImportUploads>(&self.cells, std::mem::take(&mut page)).await?;
            }
        }
        let mut rows=query_as::<_,(Uuid,Uuid,Uuid,Uuid,i64,i64,Option<Uuid>,Option<String>,bool,Option<String>,Option<i64>)>(
            "SELECT attempt,organization,repository,worker,floor(extract(epoch FROM started_at)*1000)::bigint,
                    reserved_bytes,multipart,part_key,stored,NULL::text,NULL::bigint FROM crab_billing_uploads
             UNION ALL SELECT attempt,organization,repository,worker,floor(extract(epoch FROM started_at)*1000)::bigint,
                    reserved_bytes,multipart,part_key,false,audit_digest,floor(extract(epoch FROM recovered_at)*1000)::bigint
                    FROM crab_billing_upload_recoveries"
        ).fetch(&self.pool);
        while let Some((
            attempt,
            payer,
            repository,
            worker,
            started,
            bytes,
            parent,
            part,
            stored,
            digest,
            recovered,
        )) = rows.try_next().await?
        {
            let ticket = Ticket {
                payer,
                repository,
                worker,
                attempt,
            };
            page.push(match (digest, recovered) {
                (Some(digest), Some(recovered)) => Imported::Recovery {
                    ticket,
                    started,
                    bytes,
                    parent,
                    part,
                    digest,
                    recovered,
                },
                (None, None) => Imported::Reservation {
                    ticket,
                    started,
                    bytes,
                    parent,
                    part,
                    stored,
                },
                _ => return Err(Error::Reconcile),
            });
            if page.len() == 128 {
                write::<ImportUploads>(&self.cells, std::mem::take(&mut page)).await?;
            }
        }
        if !page.is_empty() {
            write::<ImportUploads>(&self.cells, page).await?;
        }
        Ok(())
    }

    pub(crate) async fn stage_cellar(&self) -> Result<Manifest, Error> {
        self.with_claim(
            crate::cells::billing::collection::Job::Stage,
            self.copy_ledger(),
        )
        .await?
        .ok_or(Error::Conflict)
    }

    async fn copy_ledger(&self) -> Result<Manifest, Error> {
        let cells = &self.cells;
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        let merchant: Option<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT stripe_account FROM crab_billing_merchant WHERE pg_try_advisory_xact_lock(hashtextextended('crab.billing.stage',0)) FOR SHARE",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let merchant = merchant.ok_or(Error::Conflict)?;
        if merchant != self.stripe.account {
            return Err(Error::StripeMismatch);
        }
        query("SET LOCAL TIME ZONE 'UTC'").execute(&mut *tx).await?;
        query("SET LOCAL bytea_output='hex'")
            .execute(&mut *tx)
            .await?;
        // Only copy tables in the installed Crab migration. PostgreSQL quotes
        // every identifier and supplies primary-key order, including composites.
        let expected = include_str!("schema.sql")
            .lines()
            .filter_map(|s| {
                s.strip_prefix("CREATE TABLE ")
                    .and_then(|s| s.strip_suffix(" ("))
            })
            .collect::<std::collections::BTreeSet<_>>();
        let tables: Vec<(String,String)> = query_as(
            "SELECT t.relname::text,
               format('SELECT jsonb_build_array(%s)::text, to_jsonb(r)::text FROM %I.%I r ORDER BY %s',
                      k.fields,n.nspname,t.relname,k.fields)
             FROM pg_class t JOIN pg_namespace n ON n.oid=t.relnamespace
             JOIN pg_index i ON i.indrelid=t.oid AND i.indisprimary
             CROSS JOIN LATERAL (
                SELECT string_agg(quote_ident(a.attname),', ' ORDER BY x.pos) AS fields
                FROM unnest(i.indkey) WITH ORDINALITY x(num,pos)
                JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=x.num
             ) k
             WHERE n.nspname=current_schema() AND starts_with(t.relname,'crab_billing_')
             ORDER BY t.relname COLLATE \"C\"",
        ).fetch_all(&mut *tx).await?;
        if tables.is_empty() || !tables.iter().map(|(name, _)| name.as_str()).eq(expected) {
            return Err(Error::Config("unexpected billing ledger schema"));
        }
        let generation = write::<ledger::Begin>(cells, merchant).await?.output;
        let mut import = Import {
            cells,
            page: Vec::new(),
            size: 0,
            hash: blake3::Hasher::new_derive_key("crab.billing.ledger.v1"),
            manifest: Manifest {
                generation,
                tables: tables.len(),
                rows: 0,
                parts: 0,
                bytes: 0,
                digest: String::new(),
            },
        };
        for (relation, sql) in tables {
            let mut stream = query_as::<_, (String, String)>(AssertSqlSafe(sql)).fetch(&mut *tx);
            while let Some((key, payload)) = stream.try_next().await? {
                import.row(&relation, &key, &payload).await?;
            }
        }
        import.flush().await?;
        import.manifest.digest = import.hash.finalize().to_hex().to_string();
        let commit = write::<ledger::Publish>(cells, import.manifest).await?;
        let current = cells
            .query::<ledger::Current>(Address::Billing, Some(commit.receipt), ())
            .await?;
        let manifest = current
            .output
            .filter(|m| m.generation == generation)
            .ok_or(Error::Reconcile)?;
        tx.commit().await?;
        while write::<ledger::Prune>(cells, ()).await?.output {}
        Ok(manifest)
    }
}

impl Billing {
    async fn import_service(&self) -> Result<(), Error> {
        use crate::cells::billing::service::{self, Page};
        let mut after: Option<String> = None;
        loop {
            let rows = query_as::<_, (String, String, i64)>(
                "SELECT fingerprint,audit_digest,ceil(extract(epoch FROM approved_at)*1000)::bigint
                 FROM crab_billing_deployments WHERE $1::text IS NULL OR fingerprint>$1
                 ORDER BY fingerprint LIMIT $2",
            )
            .bind(&after)
            .bind(webhooks::PAGE as i64)
            .fetch_all(&self.pool)
            .await?;
            let last = rows.len() < webhooks::PAGE;
            after = rows.last().map(|row| row.0.clone());
            if !rows.is_empty() {
                write::<service::Import>(&self.cells, Page::Deployments(rows)).await?;
            }
            if last {
                break;
            }
        }
        let mut cursor: Option<Uuid> = None;
        loop {
            let rows = query_as::<
                _,
                (
                    Uuid,
                    Option<i64>,
                    i64,
                    Option<i64>,
                    Option<i64>,
                    Option<i64>,
                ),
            >(
                "SELECT organization,ceil(extract(epoch FROM payment_ready_at)*1000)::bigint,
                        ceil(extract(epoch FROM activation_retry_after)*1000)::bigint,
                        activated_at,cancellation_at,export_ends_at
                 FROM crab_billing_accounts WHERE $1::uuid IS NULL OR organization>$1
                 ORDER BY organization LIMIT $2",
            )
            .bind(cursor)
            .bind(webhooks::PAGE as i64)
            .fetch_all(&self.pool)
            .await?;
            cursor = rows.last().map(|row| row.0);
            let last = rows.len() < webhooks::PAGE;
            let items = rows
                .into_iter()
                .map(
                    |(payer, paid_ms, retry_ms, activated, cancel, end)| service::Legacy {
                        payer,
                        paid_ms,
                        retry_ms,
                        activated,
                        cancel,
                        end,
                    },
                )
                .collect();
            write::<service::Import>(&self.cells, Page::Terms(items)).await?;
            if last {
                break;
            }
        }
        let mut evidence=query_as::<_,(Uuid,Uuid,Uuid,String,i64,String)>(
            "SELECT organization,authorizing_actor,setup_attempt,deployment,activated_at,scopes::text
             FROM crab_billing_activations ORDER BY organization",
        ).fetch(&self.pool);
        while let Some((organization, actor, attempt, deployment, activated, scopes)) =
            evidence.try_next().await?
        {
            let record = service::Evidence {
                organization,
                actor,
                attempt,
                deployment,
                activated,
                scopes,
            };
            write::<service::Import>(&self.cells, Page::Receipt(record)).await?;
        }
        self.import_operations().await?;
        write::<service::Import>(&self.cells, Page::Finish).await?;
        Ok(())
    }

    async fn import_operations(&self) -> Result<(), Error> {
        use crate::cells::billing::payments::{self, Operation};
        use sqlx_core::{from_row::FromRow, row::Row};
        let mut rows=query(
            "SELECT o.organization,o.step,o.request_digest,floor(extract(epoch FROM o.started_at))::bigint AS started,
                    coalesce(o.stripe_draft,o.stripe_invoice_item) AS receipt,
                    p.period_start,p.period_end,p.active_start,p.active_end,p.stored_byte_seconds::text AS stored_byte_seconds,
                    p.downloaded_bytes,p.measured_through,p.coverage_digest,a.stripe_customer,p.invoice_status IS NOT NULL AS issued
             FROM crab_billing_invoice_operations o JOIN crab_billing_periods p USING (organization,period_start)
             JOIN crab_billing_accounts a USING(organization) ORDER BY o.organization,o.period_start,o.step"
        ).fetch(&self.pool);
        let mut page = Vec::new();
        while let Some(row) = rows.try_next().await? {
            let usage = super::UsageRow::from_row(&row)?;
            let operation = Operation {
                payer: row.try_get("organization")?,
                period: usage.period_start,
                step: row.try_get("step")?,
                digest: row.try_get("request_digest")?,
                started: row.try_get("started")?,
                receipt: row.try_get("receipt")?,
            };
            page.push(payments::Imported {
                customer: row.try_get("stripe_customer")?,
                evidence: row.try_get("coverage_digest")?,
                operation,
                usage,
                issued: row.try_get("issued")?,
            });
            if page.len() == webhooks::PAGE {
                write::<payments::Import>(&self.cells, std::mem::take(&mut page)).await?;
            }
        }
        if !page.is_empty() {
            write::<payments::Import>(&self.cells, page).await?;
        }
        Ok(())
    }

    // Backdated fixtures bypass Stripe and the activation worker. Copy their
    // service windows from the fixture database into the Billing Cell.
    #[cfg(test)]
    pub(crate) async fn seed_service(&self, payer: Uuid) {
        use crate::cells::billing::service::{self, Legacy};
        let (actor,attempt,created,customer,session,ready,paid_ms,activated,cancel,end)=
            query_as::<_,(Uuid,Uuid,i64,Option<String>,Option<String>,bool,Option<i64>,Option<i64>,Option<i64>,Option<i64>)>(
                "SELECT authorizing_actor,setup_attempt,created_at,stripe_customer,checkout_session,
                        payment_ready,ceil(extract(epoch FROM payment_ready_at)*1000)::bigint,
                        activated_at,cancellation_at,export_ends_at
                 FROM crab_billing_accounts WHERE organization=$1",
            ).bind(payer).fetch_one(&self.pool).await.unwrap();
        let setup = checkout::Setup {
            organization: payer,
            actor,
            attempt,
            created,
            customer,
            session,
            ready,
        };
        let legacy = Legacy {
            payer,
            paid_ms,
            retry_ms: 0,
            activated,
            cancel,
            end,
        };
        write::<service::Fixture>(&self.cells, (setup, legacy))
            .await
            .unwrap();
    }
}

impl Billing {
    pub(super) async fn import_headers(&self) -> Result<(), Error> {
        use crate::cells::billing::{inventory::*, physical::Target};
        use crab_metadata::capsule_protocol::RootRecord;
        use sqlx_core::row::Row;
        let mut rows = query_as::<_, (String, Option<Vec<u8>>)>(include_str!("import_headers.sql"))
            .fetch(&self.pool);
        while let Some((data, bytes)) = rows.try_next().await? {
            let h: Header = serde_json::from_str(&data).map_err(Error::MeterImport)?;
            if let Some(g) = &h.git {
                let record = RootRecord::decode(bytes.ok_or(Error::Reconcile)?.into())
                    .map_err(Error::PublicationRecord)?;
                if record.digest() != g.root {
                    return Err(Error::Reconcile);
                }
                self.stage_root(h.scope.repository, &g.root, record.bytes().as_ref())
                    .await?;
            }
            write::<Import>(&self.cells, Legacy::Baseline(h)).await?;
        }
        let mut pins = query("SELECT * FROM crab_billing_repository_transfers ORDER BY event")
            .fetch(&self.pool);
        while let Some(row) = pins.try_next().await? {
            let event: Uuid = row.try_get("event")?;
            let source = Target {
                repository: row.try_get("repository")?,
                organization: row.try_get("source")?,
                generation: row.try_get("placement_generation")?,
                epoch: row.try_get("outgoing_epoch")?,
            };
            let to = Target {
                organization: row.try_get("destination")?,
                epoch: row.try_get("incoming_epoch")?,
                ..source
            };
            let record = RootRecord::decode(row.try_get::<Vec<u8>, _>("root_record")?.into())
                .map_err(Error::PublicationRecord)?;
            self.stage_root(source.repository, record.digest(), record.bytes().as_ref())
                .await?;
            let new: Option<Uuid> = row.try_get("new_payload")?;
            let id = new.unwrap_or(event);
            let mut incoming = Header::new(
                to,
                row.try_get("provider_namespace")?,
                row.try_get("prefix")?,
                Origin::Transferred(event),
            );
            incoming.git = Some(Git {
                id,
                sequence: row.try_get("git_sequence")?,
                root: record.digest().to_owned(),
                size: record.bytes().len() as i64,
                view: row.try_get("view_digest")?,
                frontier: row.try_get("frontier_digest")?,
                etag: row.try_get("root_etag")?,
                version: row.try_get("root_version")?,
                next: 0,
                completed: None,
                projected: None,
            });
            incoming.pin_asset(
                row.try_get::<Option<Uuid>, _>("new_asset")?
                    .unwrap_or(event),
                (row.try_get("asset_sequence")?, row.try_get("asset_digest")?),
                None,
            );
            let names: Vec<String> = row.try_get("ref_names")?;
            let heads: Vec<Vec<u8>> = row.try_get("ref_records")?;
            if names.len() != heads.len() {
                return Err(Error::Reconcile);
            }
            self.save_heads(
                id,
                crate::cells::billing::payload::INITIAL,
                names.into_iter().zip(heads).collect(),
            )
            .await?;
            let pin = Pin {
                event,
                source,
                revision: row.try_get("prepared_revision")?,
                payload: row.try_get("old_payload")?,
                asset: row.try_get("old_asset")?,
                incoming,
                completed: new.is_some(),
            };
            write::<Import>(&self.cells, Legacy::Transfer(pin)).await?;
        }
        write::<Import>(&self.cells, Legacy::Finish).await?;
        Ok(())
    }
}
