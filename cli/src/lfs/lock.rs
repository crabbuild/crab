//! Product policy for direct-storage file locks.
//!
//! The public API in v2.0.0-alpha.1 accepts the CLI store and returns Crab
//! errors. Keep that boundary while sharing all record operations with HTTP.

use std::time::Duration;

pub use crab_lfs::LockRecord;
use crab_lfs::{LfsLockError, LfsLockManager, LockResult};
use crab_storage::StoreLayout;
use tokio_util::sync::CancellationToken;

use crate::core::error::{CrabError, Result};
use crate::storage::store::Store;

/// Advisory file locks with publication coordination for the Git LFS namespace.
pub struct LockManager {
    records: LfsLockManager,
    publication: Option<StoreLayout<crab_storage::Store>>,
}

impl LockManager {
    /// Creates a file lock manager for a custom namespace.
    #[must_use]
    pub fn new(store: Store, prefix: &str, namespace: &str) -> Self {
        let store = store.into_storage();
        let namespace = namespace.trim_matches('/');
        let publication =
            (namespace == "lfs/locks").then(|| StoreLayout::new(store.clone(), prefix.into()));
        Self {
            records: LfsLockManager::new(store, prefix, namespace),
            publication,
        }
    }

    /// Creates a manager for native Crab file locks.
    #[must_use]
    pub fn native(store: Store, prefix: &str) -> Self {
        Self::new(store, prefix, "locks/files")
    }

    /// Creates a manager for Git LFS locks shared with hosted publication.
    #[must_use]
    pub fn lfs(store: Store, prefix: &str) -> Self {
        Self::new(store, prefix, "lfs/locks")
    }

    async fn mutate<T>(
        &self,
        operation: impl AsyncFnOnce(&LfsLockManager) -> LockResult<T>,
    ) -> Result<T> {
        let Some(layout) = &self.publication else {
            return operation(&self.records).await.map_err(CrabError::from);
        };
        // Hosted receive holds this lease between checking locks and committing refs.
        crab_remote::publication::with_internal_lease(
            layout.store(),
            layout,
            crab_coordination::LFS_LOCKS_RESOURCE,
            Duration::from_secs(30),
            &CancellationToken::new(),
            |cancel| async move {
                let records = self.records.under_lease(cancel);
                operation(&records).await.map_err(CrabError::from)
            },
        )
        .await
    }

    /// Acquires a non-expiring lock or returns the owner's existing lock.
    pub async fn lock(&self, path: &str, owner: &str) -> Result<LockRecord> {
        self.lock_with_expiry(path, owner, None).await
    }

    /// Acquires a lock with an optional lifetime.
    pub async fn lock_with_expiry(
        &self,
        path: &str,
        owner: &str,
        expires_in: Option<Duration>,
    ) -> Result<LockRecord> {
        self.mutate(async |records| records.lock_with_expiry(path, owner, expires_in).await)
            .await
    }

    /// Releases an active lock owned by the caller.
    pub async fn unlock(&self, path: &str, owner: &str) -> Result<()> {
        self.unlock_with_id(path, owner, None).await
    }

    /// Releases a lock after checking the owner and optional lock ID.
    pub async fn unlock_with_id(
        &self,
        path: &str,
        owner: &str,
        lock_id: Option<&str>,
    ) -> Result<()> {
        self.mutate(async |records| records.unlock_with_id(path, owner, lock_id).await)
            .await?;
        Ok(())
    }

    /// Releases a lock by path, treating an absent record as already released.
    pub async fn force_unlock(&self, path: &str) -> Result<()> {
        self.mutate(async |records| match records.force_unlock(path).await {
            Ok(_) | Err(LfsLockError::NotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        })
        .await
    }

    pub(crate) async fn force_unlock_with_id(&self, path: &str, id: &str) -> Result<()> {
        self.mutate(async |records| records.force_unlock_with_id(path, id).await)
            .await?;
        Ok(())
    }

    /// Lists active locks.
    pub async fn list(&self) -> Result<Vec<LockRecord>> {
        self.records.list().await.map_err(CrabError::from)
    }

    /// Lists unreleased locks, including expired records.
    pub async fn list_all(&self) -> Result<Vec<LockRecord>> {
        self.records.list_all().await.map_err(CrabError::from)
    }

    /// Lists the keys of malformed lock records.
    pub async fn verify_locks(&self) -> Result<Vec<String>> {
        self.records.verify_locks().await.map_err(CrabError::from)
    }

    /// Returns active locks on the supplied paths held by another owner.
    pub async fn check_conflicts(&self, paths: &[String], owner: &str) -> Result<Vec<LockRecord>> {
        self.records
            .check_conflicts(paths, owner)
            .await
            .map_err(CrabError::from)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used)]
#[path = "lock_tests.rs"]
mod tests;
