use crab_git::lfs_pointer::{LFS_VERSION_URL, LfsPointer};
use crab_lfs::LfsObjectStore;
use object_store::path::Path;
use sqlx_core::query::query;

use crate::repository::Repository;

use super::{Billing, Error, root_transitions::placement};

mod expiry;

pub(super) const UPLOAD_GRACE_SECONDS: i64 = 24 * 60 * 60;

pub(super) fn object_path(repository: &Repository, key: &str) -> Result<Path, Error> {
    let oid = key.rsplit('/').next().ok_or(Error::Reconcile)?;
    let pointer = LfsPointer::parse(
        format!("version {LFS_VERSION_URL}\noid sha256:{oid}\nsize 0\n").as_bytes(),
    )
    .map_err(|_| Error::Reconcile)?;
    let path =
        LfsObjectStore::object_path_for_prefix(repository.layout.repo_prefix(), &pointer.oid);
    if path.as_ref() != key {
        return Err(Error::Reconcile);
    }
    Ok(path)
}

impl Billing {
    pub(crate) async fn protect_lfs_uploads(
        &self,
        repository: &Repository,
        oids: &[[u8; 32]],
    ) -> Result<(), Error> {
        if oids.is_empty() {
            return Ok(());
        }
        let keys = oids
            .iter()
            .map(|oid| {
                LfsObjectStore::object_path_for_prefix(repository.layout.repo_prefix(), oid)
                    .to_string()
            })
            .collect::<Vec<_>>();
        query("INSERT INTO crab_billing_lfs_upload_protection AS saved
                   (repository,placement_generation,object_key,protected_at)
               SELECT $1,$2,key,statement_timestamp() FROM (SELECT DISTINCT unnest($3::text[]) AS key) objects
               ON CONFLICT (repository,placement_generation,object_key) DO UPDATE
               SET protected_at=GREATEST(saved.protected_at,EXCLUDED.protected_at), expiry_retry_at='-infinity'")
            .bind(repository.id).bind(placement(repository)?).bind(&keys)
            .execute(&self.pool).await?;
        Ok(())
    }
}
