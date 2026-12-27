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

    // Backdated fixtures bypass Stripe and the activation worker. Install the
    // same service window in the Cell and its usage projection.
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
