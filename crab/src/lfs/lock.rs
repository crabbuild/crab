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

    async fn mutate<T>(&self, operation: impl Future<Output = LockResult<T>>) -> Result<T> {
        let Some(layout) = &self.publication else {
            return operation.await.map_err(CrabError::from);
        };
        // Hosted receive holds this lease between checking locks and committing refs.
        crab_remote::publication::with_internal_lease(
            layout.store(),
            layout,
            crab_coordination::LFS_LOCKS_RESOURCE,
            Duration::from_secs(30),
            &CancellationToken::new(),
            |cancel| async move {
                if cancel.is_cancelled() {
                    return Err(CrabError::Cancelled);
                }
                // Drain an admitted CAS before releasing the lease, even on cancellation.
                operation.await.map_err(CrabError::from)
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
        self.mutate(self.records.lock_with_expiry(path, owner, expires_in))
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
        self.mutate(self.records.unlock_with_id(path, owner, lock_id))
            .await?;
        Ok(())
    }

    /// Releases a lock by path, treating an absent record as already released.
    pub async fn force_unlock(&self, path: &str) -> Result<()> {
        self.mutate(async {
            match self.records.force_unlock(path).await {
                Ok(_) | Err(LfsLockError::NotFound { .. }) => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
    }

    pub(crate) async fn force_unlock_with_id(&self, path: &str, id: &str) -> Result<()> {
        self.mutate(self.records.force_unlock_with_id(path, id))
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
mod tests {
    use super::*;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    fn memory_store() -> Store {
        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        Store::new(inner)
    }

    fn lock_manager(store: &Store) -> LockManager {
        LockManager::native(store.clone(), "repo")
    }

    #[tokio::test]
    async fn lock_different_owner_conflicts() {
        let store = memory_store();
        let mgr = lock_manager(&store);

        mgr.lock("models/large.bin", "alice").await.unwrap();
        let err = mgr
            .lock("models/large.bin", "bob")
            .await
            .expect_err("should conflict");
        assert!(
            matches!(err, CrabError::LfsLockConflict { ref owner, .. } if owner == "alice"),
            "expected LfsLockConflict from alice, got {err:?}"
        );
    }

    #[tokio::test]
    async fn force_unlock_nonexistent_is_ok() {
        let store = memory_store();
        let mgr = lock_manager(&store);

        mgr.force_unlock("no/such/file").await.unwrap();
    }

    #[tokio::test]
    async fn stale_unlock_id_cannot_release_replacement_lock() {
        let store = memory_store();
        let mgr = lock_manager(&store);

        let first = mgr.lock("file.bin", "alice").await.unwrap();
        mgr.unlock_with_id("file.bin", "alice", Some(&first.id))
            .await
            .unwrap();
        let replacement = mgr.lock("file.bin", "bob").await.unwrap();

        let error = mgr
            .unlock_with_id("file.bin", "alice", Some(&first.id))
            .await
            .expect_err("stale owner and ID must not release replacement");
        assert!(matches!(error, CrabError::LfsLockConflict { .. }));
        assert_eq!(mgr.list().await.unwrap(), vec![replacement]);
    }

    #[tokio::test]
    async fn direct_storage_mutations_respect_hosted_publication() {
        let store = memory_store();
        let manager = LockManager::lfs(store.clone(), "repo");
        let shared = LfsLockManager::lfs(store.clone().into_storage(), "repo");
        let saved = manager.lock("asset.bin", "alice").await.unwrap();
        let lease = crab_coordination::PushLock::acquire_internal(
            store.into_storage().inner(),
            "repo",
            crab_coordination::LFS_LOCKS_RESOURCE,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(manager.lock("other.bin", "bob").await.is_err());
        assert!(manager.unlock("asset.bin", "alice").await.is_err());
        assert!(manager.force_unlock("asset.bin").await.is_err());
        assert!(
            manager
                .force_unlock_with_id("asset.bin", &saved.id)
                .await
                .is_err()
        );
        assert_eq!(shared.list().await.unwrap(), vec![saved]);
        lease.release().await.unwrap();
        manager.unlock("asset.bin", "alice").await.unwrap();
        assert!(shared.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn force_by_id_cannot_release_a_replacement() {
        let manager = LockManager::lfs(memory_store(), "repo");
        let first = manager.lock("asset.bin", "alice").await.unwrap();
        manager.force_unlock("asset.bin").await.unwrap();
        let current = manager.lock("asset.bin", "bob").await.unwrap();
        assert!(matches!(
            manager.force_unlock_with_id("asset.bin", &first.id).await,
            Err(CrabError::Configuration { .. })
        ));
        assert_eq!(manager.list().await.unwrap(), vec![current]);
    }
}
