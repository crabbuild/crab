//! Copy one consistent ledger while PostgreSQL remains the billing authority.

use crate::cells::billing::{
    ImportEgress, Ticket, checkout,
    custody::{ImportUploads, Imported},
    webhooks,
};
use futures_util::TryStreamExt;
use sqlx_core::{query::query, query_as::query_as, sql_str::AssertSqlSafe};
use uuid::Uuid;

use super::{Billing, Error, write};
use crate::cells::{
    Address, CellClient,
    billing::ledger::{self, Manifest, Part},
};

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
        let cells = &self.cells;
        // Hold the merchant lock until publication. Resuming collection cannot
        // race the copy, and other writers remain visible only to a later run.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        let merchant: Option<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT stripe_account FROM crab_billing_merchant WHERE collection_paused
             AND pg_try_advisory_xact_lock(hashtextextended('crab.billing.stage',0)) FOR SHARE",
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
