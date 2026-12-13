use crab_write::capsule_protocol::PublicationCandidate;
use object_store::path::Path;
use sqlx_core::{query::query, query_as::query_as};
use sqlx_postgres::PgConnection;
use uuid::Uuid;

use crate::{app, repository::Repository, server::Server};

use super::{Billing, Error, root_transitions::placement};

#[derive(serde::Serialize)]
pub(crate) struct Status {
    pub(crate) max_bytes: Option<i64>,
    pub(crate) reserved_bytes: i64,
}

impl Billing {
    pub(crate) async fn storage_limit(&self, payer: Uuid) -> Result<Status, Error> {
        let (max_bytes, reserved_bytes) = query_as(
            "SELECT storage_max_bytes,storage_reserved_bytes FROM crab_billing_accounts WHERE organization=$1",
        )
        .bind(payer)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::Conflict)?;
        Ok(Status {
            max_bytes,
            reserved_bytes,
        })
    }

    pub(crate) async fn set_storage_limit(&self, payer: Uuid, bytes: i64) -> Result<Status, Error> {
        let reserved_bytes = sqlx_core::query_scalar::query_scalar(
            "UPDATE crab_billing_accounts SET storage_max_bytes=$2 WHERE organization=$1
             RETURNING storage_reserved_bytes",
        )
        .bind(payer)
        .bind(bytes)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::Conflict)?;
        tracing::info!(organization=%payer, max_bytes=bytes, "Updated managed storage limit");
        Ok(Status {
            max_bytes: Some(bytes),
            reserved_bytes,
        })
    }

    pub(crate) async fn reserve_publication(
        &self,
        repo: &Repository,
        candidate: &PublicationCandidate,
    ) -> Result<(), Error> {
        let layout = &repo.layout;
        let leaf = &candidate.descriptor;
        let mut objects = vec![(layout.capsule_path(&leaf.run_hash), leaf.run_size)];
        objects.extend(
            candidate
                .runs
                .iter()
                .map(|(hash, size)| (layout.capsule_path(hash), *size)),
        );
        if let Some(delta) = &candidate.catalog {
            objects.extend(
                delta
                    .shards()
                    .iter()
                    .map(|(hash, entry)| (layout.shard_path(hash), entry.encoded_size())),
            );
            objects.extend(
                delta
                    .xorbs()
                    .iter()
                    .map(|(hash, entry)| (layout.xorb_path(hash), entry.encoded_size())),
            );
        }
        self.reserve_objects(repo, objects).await
    }

    pub(crate) async fn reserve_objects(
        &self,
        repo: &Repository,
        objects: impl IntoIterator<Item = (Path, u64)>,
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        reserve(&mut tx, repo, objects).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn release_collected(
        &self,
        repo: &Repository,
        keys: &[String],
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        release(&mut tx, repo, Release::Collected(keys)).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl Server {
    pub(crate) async fn reserve_asset_storage(
        &self,
        repo: &Repository,
        key: &Path,
        bytes: u64,
    ) -> app::Result<()> {
        let Some(billing) = &self.billing else {
            return Ok(());
        };
        billing
            .reserve_objects(repo, [(key.clone(), bytes)])
            .await
            .map_err(|error| app::Error::RepositoryBilling(Box::new(error)))
    }
}

pub(super) async fn reserve(
    tx: &mut PgConnection,
    repo: &Repository,
    objects: impl IntoIterator<Item = (Path, u64)>,
) -> Result<(), Error> {
    let Some(payer) = repo.owning_organization() else {
        return Ok(());
    };
    reserve_at(tx, payer, repo.id, placement(repo)?, objects).await
}

pub(super) async fn reserve_at(
    tx: &mut PgConnection,
    payer: Uuid,
    repository: Uuid,
    generation: i64,
    objects: impl IntoIterator<Item = (Path, u64)>,
) -> Result<(), Error> {
    let mut keys = Vec::new();
    let mut sizes = Vec::new();
    for (key, size) in objects {
        keys.push(key.to_string());
        sizes.push(i64::try_from(size).map_err(|_| Error::Reconcile)?);
    }
    claim(tx, payer, repository, generation, &keys, &sizes, None).await
}

// The transfer lease freezes the source. Keep both reservations until the
// catalog decision has been replayed, including after a lost CAS response.
pub(super) async fn reserve_transfer(
    tx: &mut PgConnection,
    repo: &Repository,
    destination: Uuid,
) -> Result<(), Error> {
    let source = repo.owning_organization().ok_or(Error::Conflict)?;
    claim(
        tx,
        destination,
        repo.id,
        placement(repo)?,
        &[],
        &[],
        Some(source),
    )
    .await
}

async fn claim(
    tx: &mut PgConnection,
    payer: Uuid,
    repository: Uuid,
    generation: i64,
    keys: &[String],
    sizes: &[i64],
    source: Option<Uuid>,
) -> Result<(), Error> {
    // Lock before taking the statement snapshot used to price new keys.
    // This also serializes limit changes and releases across replicas.
    let Some((limit, used)): Option<(Option<i64>, i64)> = query_as(
        "SELECT storage_max_bytes,storage_reserved_bytes FROM crab_billing_accounts
         WHERE organization=$1 FOR UPDATE",
    )
    .bind(payer)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return if source.is_none() {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    };
    // A fresh writer may reuse a key after an interrupted sweep. Clear
    // the old deletion intent without spending the existing reservation twice.
    let (growth, inconsistent): (i64, bool) = query_as(
        "WITH incoming AS (
            SELECT DISTINCT * FROM unnest($4::text[], $5::bigint[]) AS input(object_key,encoded_bytes)
            UNION ALL
            SELECT object_key,encoded_bytes FROM crab_billing_storage_claims
             WHERE organization=$6 AND repository=$2 AND placement_generation=$3
         ), added AS (
            INSERT INTO crab_billing_storage_claims AS saved
                 (organization,repository,placement_generation,object_key,encoded_bytes)
            SELECT $1,$2,$3,object_key,max(encoded_bytes) FROM incoming GROUP BY object_key
            ON CONFLICT (organization,object_key,repository,placement_generation)
            DO UPDATE SET sweep_digest=NULL WHERE saved.sweep_digest IS NOT NULL
            RETURNING object_key,encoded_bytes
         )
         SELECT COALESCE(sum(encoded_bytes),0)::bigint,
            EXISTS (SELECT 1 FROM incoming i JOIN crab_billing_storage_claims c USING (object_key)
                    WHERE c.organization=$1 AND c.encoded_bytes<>i.encoded_bytes)
            OR EXISTS (SELECT 1 FROM incoming GROUP BY object_key HAVING count(*)>1)
         FROM added a WHERE NOT EXISTS (SELECT 1 FROM crab_billing_storage_claims c
                                       WHERE c.organization=$1 AND c.object_key=a.object_key)",
    ).bind(payer).bind(repository).bind(generation).bind(keys).bind(sizes).bind(source)
     .fetch_one(&mut *tx).await?;
    if inconsistent {
        return Err(Error::Reconcile);
    }
    if growth > 0 {
        let next = used.checked_add(growth).ok_or(Error::StorageLimit)?;
        if limit.is_some_and(|max| next > max) {
            return Err(Error::StorageLimit);
        }
        query("UPDATE crab_billing_accounts SET storage_reserved_bytes=$2 WHERE organization=$1")
            .bind(payer)
            .bind(next)
            .execute(tx)
            .await?;
    }
    Ok(())
}

pub(super) enum Release<'a> {
    Transfer,
    Collected(&'a [String]),
    Swept(&'a [String], &'a str),
}

// Called only under exclusive cleanup admission or at a verified handoff.
// A sibling repository can still retain the same physical Xet key.
pub(super) async fn release(
    tx: &mut PgConnection,
    repo: &Repository,
    reason: Release<'_>,
) -> Result<(), Error> {
    let Some(payer) = repo.owning_organization() else {
        return Ok(());
    };
    release_at(tx, payer, repo.id, placement(repo)?, reason).await
}

pub(super) async fn release_at(
    tx: &mut PgConnection,
    payer: Uuid,
    repository: Uuid,
    generation: i64,
    reason: Release<'_>,
) -> Result<(), Error> {
    let (keys, sweep) = match reason {
        Release::Transfer => (None, None),
        Release::Collected(keys) => (Some(keys), None),
        Release::Swept(keys, digest) => (Some(keys), Some(digest)),
    };
    query("SELECT organization FROM crab_billing_accounts WHERE organization=$1 FOR UPDATE")
        .bind(payer)
        .execute(&mut *tx)
        .await?;
    query(
        "WITH removed AS (
            DELETE FROM crab_billing_storage_claims
             WHERE organization=$1 AND repository=$2 AND placement_generation=$3
               AND ($4::text[] IS NULL OR object_key=ANY($4))
               AND ($5::text IS NULL OR sweep_digest=$5)
             RETURNING object_key,encoded_bytes
         )
         UPDATE crab_billing_accounts SET storage_reserved_bytes=storage_reserved_bytes-(
            SELECT COALESCE(sum(encoded_bytes),0)::bigint FROM removed r
             WHERE NOT EXISTS (SELECT 1 FROM crab_billing_storage_claims c
               WHERE c.organization=$1 AND c.object_key=r.object_key
                 AND (c.repository,c.placement_generation)<>($2,$3))
         ) WHERE organization=$1",
    )
    .bind(payer)
    .bind(repository)
    .bind(generation)
    .bind(keys)
    .bind(sweep)
    .execute(tx)
    .await?;
    Ok(())
}
