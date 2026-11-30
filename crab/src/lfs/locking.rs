//! Product serialization for advisory lock mutations sharing storage with hosted Git.

use crate::core::error::{CrabError, Result};
use crab_lfs::LfsLockManager;
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

pub(crate) async fn mutate<T, F, Fut>(manager: &LfsLockManager, action: F) -> Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let cancel = CancellationToken::new();
    let layout = crab_storage::StoreLayout::new(manager.store().clone(), manager.prefix().into());
    // Hosted publication holds this same resource through its final check and
    // ref commit. Direct-storage mutation must not race that protected window.
    crab_remote::publication::with_internal_lease(
        manager.store(),
        &layout,
        crab_coordination::LFS_LOCKS_RESOURCE,
        Duration::from_secs(30),
        &cancel,
        |lease_cancel| async move {
            if lease_cancel.is_cancelled() {
                return Err(CrabError::Cancelled);
            }
            // An admitted storage CAS may complete after cancellation. Drain
            // its outcome before releasing the publication resource lease.
            action().await
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_lfs::{
        LockAuthority,
        lock::preparation::{CertificationAction, Certify, Operator},
    };
    use std::sync::Arc;

    #[tokio::test]
    async fn direct_storage_mutation_respects_the_hosted_publication_resource_lease() {
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_target_identity([9; 32]);
        let manager = LfsLockManager::lfs(store.clone(), "repo");
        for revision in 0..2 {
            manager
                .certify_preparation(Certify {
                    source: manager.preparation_source().unwrap(),
                    expected_revision: revision,
                    action: CertificationAction::Advance,
                    operator: Operator {
                        authority: LockAuthority::Local,
                        reason: "Prepare CLI lease fixture".into(),
                    },
                    writers_drained: true,
                })
                .await
                .unwrap();
        }
        let lease = crab_coordination::PushLock::acquire_internal(
            store.inner(),
            "repo",
            crab_coordination::LFS_LOCKS_RESOURCE,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let authority = LockAuthority::DirectStorageAdvisory {
            identity: "advisory-client".into(),
        };
        assert!(
            mutate(&manager, || async {
                Ok(manager.lock("asset.bin", &authority, "client").await?)
            })
            .await
            .is_err()
        );
        assert!(manager.list().await.unwrap().is_empty());
        lease.release().await.unwrap();
        let saved = mutate(&manager, || async {
            Ok(manager.lock("asset.bin", &authority, "client").await?)
        })
        .await
        .unwrap();
        assert_eq!(manager.find_by_path("asset.bin").await.unwrap(), saved);
    }

    #[tokio::test(start_paused = true)]
    async fn lease_loss_drains_the_admitted_lock_outcome_without_releasing_its_successor() {
        use crab_coordination::{
            LFS_LOCKS_RESOURCE, PushLock, PushLockPayload, internal_lock_path,
        };
        use crab_storage::test_support::CountingObjectStore;
        use object_store::path::Path;

        let backend = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let store = crab_storage::Store::new(backend.clone()).with_target_identity(rand::random());
        let manager = Arc::new(LfsLockManager::lfs(store.clone(), "repo"));
        for revision in 0..2 {
            manager
                .certify_preparation(Certify {
                    source: manager.preparation_source().unwrap(),
                    expected_revision: revision,
                    action: CertificationAction::Advance,
                    operator: Operator {
                        authority: LockAuthority::Local,
                        reason: "Prepare isolated CLI drain fixture".into(),
                    },
                    writers_drained: true,
                })
                .await
                .unwrap();
        }
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (finish, finished) = tokio::sync::oneshot::channel();
        let work_manager = Arc::clone(&manager);
        let worker = tokio::spawn(async move {
            let action_manager = Arc::clone(&work_manager);
            mutate(&work_manager, move || async move {
                let authority = LockAuthority::DirectStorageAdvisory {
                    identity: "advisory-client".into(),
                };
                let saved = action_manager
                    .lock("asset.bin", &authority, "client")
                    .await?;
                entered.send(saved.clone()).unwrap();
                finished.await.unwrap();
                Ok(saved)
            })
            .await
        });
        let saved = tokio::time::timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let lease_path =
            Path::from(internal_lock_path(manager.prefix(), LFS_LOCKS_RESOURCE).unwrap());
        let (body, etag) = store.get_with_etag(&lease_path).await.unwrap();
        let holder: PushLockPayload = serde_json::from_slice(&body).unwrap();
        store
            .update(
                &lease_path,
                bytes::Bytes::from(
                    serde_json::to_vec(&PushLockPayload::released(holder.holder)).unwrap(),
                ),
                etag,
            )
            .await
            .unwrap();
        let before = backend
            .requests()
            .iter()
            .filter(|read| read.location == lease_path.as_ref())
            .count();
        tokio::task::yield_now().await;
        // Exercise the existing 30-second lease's normal renewal interval.
        tokio::time::advance(Duration::from_secs(11)).await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
            if backend
                .requests()
                .iter()
                .filter(|read| read.location == lease_path.as_ref())
                .count()
                > before
            {
                break;
            }
        }
        assert!(
            backend
                .requests()
                .iter()
                .filter(|read| read.location == lease_path.as_ref())
                .count()
                > before
        );
        assert!(!worker.is_finished());
        let mut successor = PushLock::acquire_internal(
            store.inner(),
            manager.prefix(),
            LFS_LOCKS_RESOURCE,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        finish.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            saved
        );
        assert_eq!(manager.find_by_path("asset.bin").await.unwrap(), saved);
        // Cleanup by the losing operation must preserve a newer lease holder.
        successor.renew().await.unwrap();
        successor.release().await.unwrap();
    }
}
