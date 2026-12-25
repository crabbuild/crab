//! Copy one consistent ledger while PostgreSQL remains the billing authority.

use futures_util::TryStreamExt;
use sqlx_core::{query::query, query_as::query_as, sql_str::AssertSqlSafe};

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
