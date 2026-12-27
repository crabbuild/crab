use crate::cells::billing::physical::{self, Change, Outcome, Phase, Target};
use crab_write::capsule_protocol::PublicationCandidate;
use object_store::path::Path;
use uuid::Uuid;

use crate::{
    app, cells::repository::git_publication::BillingOwner, repository::Repository, server::Server,
};

use super::{Billing, Error, root_transitions::placement};

#[derive(serde::Serialize)]
pub(crate) struct Status {
    pub(crate) max_bytes: Option<i64>,
    pub(crate) reserved_bytes: i64,
}

// A Cell request permits 4 MiB. Leave space for the command envelope
// and bound each JSON tuple including worst-case string escaping.
fn claim_page(objects: &[(String, i64)]) -> usize {
    let mut remaining = 3 * 1024 * 1024usize;
    for (index, (path, _)) in objects.iter().enumerate() {
        let Some(rest) = remaining.checked_sub(6 * path.len() + 32) else {
            return index;
        };
        remaining = rest;
    }
    objects.len()
}

impl Billing {
    pub(crate) async fn storage_limit(&self, payer: Uuid) -> Result<Status, Error> {
        let (max_bytes, reserved_bytes) = self
            .read::<physical::Balance>(payer)
            .await?
            .ok_or(Error::Conflict)?;
        Ok(Status {
            max_bytes,
            reserved_bytes,
        })
    }

    pub(crate) async fn set_storage_limit(&self, payer: Uuid, bytes: i64) -> Result<Status, Error> {
        let reserved_bytes = super::write::<physical::SetLimit>(&self.cells, (payer, bytes))
            .await?
            .output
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
        let Some(organization) = repo.owning_organization() else {
            return Ok(());
        };
        let owner = BillingOwner {
            organization,
            ownership_epoch: repo.ownership_epoch,
        };
        self.reserve_at(owner, repo.id, placement(repo)?, objects)
            .await
    }

    pub(super) async fn reserve_at(
        &self,
        owner: BillingOwner,
        repository: Uuid,
        generation: i64,
        objects: impl IntoIterator<Item = (Path, u64)>,
    ) -> Result<(), Error> {
        let target = Target {
            organization: owner.organization,
            epoch: i64::from(owner.ownership_epoch),
            repository,
            generation,
        };
        let objects = objects
            .into_iter()
            .map(|(k, n)| {
                Ok((
                    k.to_string(),
                    i64::try_from(n).map_err(|_| Error::Reconcile)?,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        self.change_claims(target, Change::Reserve(objects)).await
    }

    pub(super) async fn change_claims(&self, target: Target, change: Change) -> Result<(), Error> {
        let mut change = change;
        if let Change::Reserve(objects) | Change::Protect(objects) = &change
            && claim_page(objects) < objects.len()
        {
            let batch = Uuid::now_v7();
            let mut remaining = objects.as_slice();
            let mut parts = 0;
            while !remaining.is_empty() {
                let size = claim_page(remaining);
                if size == 0 {
                    return Err(Error::Reconcile);
                }
                let (page, rest) = remaining.split_at(size);
                let stage = Change::Stage {
                    batch,
                    part: parts,
                    objects: page.to_vec(),
                };
                accepted(
                    super::write::<physical::Apply>(&self.cells, (target, stage))
                        .await?
                        .output,
                )?;
                parts += 1;
                remaining = rest;
            }
            change = Change::Admit {
                batch,
                parts,
                protect: matches!(change, Change::Protect(_)),
            };
        }
        accepted(
            super::write::<physical::Apply>(&self.cells, (target, change))
                .await?
                .output,
        )
    }

    pub(super) async fn transfer_claims(
        &self,
        event: Uuid,
        source: Target,
        destination: Uuid,
        phase: Phase,
    ) -> Result<(), Error> {
        accepted(
            super::write::<physical::Transfer>(&self.cells, (event, source, destination, phase))
                .await?
                .output,
        )
    }

    pub(crate) async fn release_collected(
        &self,
        repo: &Repository,
        keys: &[String],
    ) -> Result<(), Error> {
        if repo.owning_organization().is_none() {
            return Ok(());
        }
        self.change_claims(target(repo)?, Change::Collect(keys.to_vec()))
            .await
    }
}

pub(super) fn target(repo: &Repository) -> Result<Target, Error> {
    Ok(Target {
        organization: repo.owning_organization().ok_or(Error::Reconcile)?,
        repository: repo.id,
        epoch: i64::from(repo.ownership_epoch),
        generation: placement(repo)?,
    })
}

pub(super) fn accepted(outcome: Outcome) -> Result<(), Error> {
    match outcome {
        Outcome::Applied => Ok(()),
        Outcome::Limit => Err(Error::StorageLimit),
        Outcome::Inconsistent => Err(Error::Reconcile),
        Outcome::Conflict => Err(Error::Conflict),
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
