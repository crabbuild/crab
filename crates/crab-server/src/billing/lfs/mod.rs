use crate::cells::billing::physical::Change;
use crab_git::lfs_pointer::{LFS_VERSION_URL, LfsPointer};
use crab_lfs::LfsObjectStore;
use object_store::path::Path;

use crate::repository::Repository;

use super::{Billing, Error, capacity::target};

mod expiry;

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
        objects: &[([u8; 32], u64)],
    ) -> Result<(), Error> {
        if objects.is_empty() {
            return Ok(());
        }
        let scope = target(repository)?;
        let paths = objects
            .iter()
            .map(|(oid, size)| {
                let path =
                    LfsObjectStore::object_path_for_prefix(repository.layout.repo_prefix(), oid);
                Ok((
                    path.to_string(),
                    i64::try_from(*size).map_err(|_| Error::Reconcile)?,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        self.change_claims(scope, Change::Protect(paths)).await
    }
}
