use super::*;
use crab_coordination::{GcFenceLease, PushLock};
use std::time::Duration;

const RESOURCE: &str = "git-read-admission-17";
const TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug)]
enum Change {
    Renew,
    ReleasedReadLock,
    UnknownKey,
}

#[derive(Default)]
pub(super) struct CensusHook {
    pending: Mutex<Option<(GcFenceLease, Change)>>,
    calls: AtomicUsize,
    fired: AtomicUsize,
}

impl std::fmt::Debug for CensusHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CensusHook").finish_non_exhaustive()
    }
}

impl CensusHook {
    fn arm(&self, lease: GcFenceLease, change: Change) {
        self.calls.store(0, Ordering::SeqCst);
        self.fired.store(0, Ordering::SeqCst);
        *self.pending.lock().unwrap() = Some((lease, change));
    }

    pub(super) fn before_list(&self, prefix: Option<&Path>) -> Option<CensusChange> {
        let mut pending = self.pending.lock().unwrap();
        if !pending.as_ref().is_some_and(|(lease, _)| {
            prefix.is_some_and(|prefix| prefix.as_ref().trim_end_matches('/') == lease.domain())
        }) {
            return None;
        }
        // The coordination inspector lists domain/locks while holding the
        // operation mutex. Only renew between the outer repository inventories.
        if self.calls.fetch_add(1, Ordering::SeqCst) != 1 {
            return None;
        }
        let (lease, change) = pending.take()?;
        self.fired.fetch_add(1, Ordering::SeqCst);
        Some(CensusChange { lease, change })
    }
}

pub(super) struct CensusChange {
    lease: GcFenceLease,
    change: Change,
}

impl CensusChange {
    pub(super) async fn apply(self, store: &Arc<dyn ObjectStore>) -> object_store::Result<()> {
        let domain = self.lease.domain();
        let coordination_error = |source| object_store::Error::Generic {
            store: "census actor",
            source: Box::new(source),
        };
        match self.change {
            Change::Renew => self.lease.renew().await.map_err(coordination_error),
            Change::ReleasedReadLock => {
                let claim = PushLock::acquire_internal(store, domain, RESOURCE, TTL)
                    .await
                    .map_err(coordination_error)?;
                claim.release().await.map_err(coordination_error)
            }
            Change::UnknownKey => {
                store
                    .put_opts(
                        &Path::from(format!("{domain}/locks/unrecognized")),
                        bytes::Bytes::from_static(b"unknown control").into(),
                        PutOptions::default(),
                    )
                    .await?;
                Ok(())
            }
        }
    }
}

async fn released_read_lock(catalog: &CatalogStore, domain: &str) {
    let lock = PushLock::acquire_internal(catalog.root.store.inner(), domain, RESOURCE, TTL)
        .await
        .unwrap();
    lock.release().await.unwrap();
}

#[tokio::test]
async fn owned_census_allows_actual_renewal_but_rejects_foreign_coordination_changes() {
    for change in [Change::Renew, Change::ReleasedReadLock, Change::UnknownKey] {
        let (catalog, recorded, target) = pending(1).await;
        let domain = catalog
            .root
            .repository_prefix(&format!("git-imports/{}", target.repository))
            .unwrap();
        released_read_lock(&catalog, &domain).await;
        let lease = GcFenceLease::acquire_sweep(catalog.root.store.inner(), &domain, TTL)
            .await
            .unwrap();
        let root_path = catalog
            .root
            .repository_layout(domain.clone())
            .capsule_root_path();
        let before_root = bytes(&catalog, &root_path).await;
        let before_job = bytes(&catalog, &target.job.path(&catalog.root)).await;
        lease.read_retention_time().await.unwrap();
        recorded.census_hook.arm(lease.clone(), change);
        let result = catalog
            .inspect_under_owned_lease_for_test(&target, &lease, &CancellationToken::new())
            .await;
        let still_owned = lease.read_retention_time().await;
        let released = lease.release().await;
        still_owned.unwrap();
        released.unwrap();
        assert_eq!(recorded.census_hook.fired.load(Ordering::SeqCst), 1);
        let result = result.unwrap();
        match change {
            Change::Renew => assert!(
                matches!(result, ImportRecoveryInspection::Eligible { .. }),
                "actual own renewal must preserve eligibility: {result:?}"
            ),
            _ => assert_eq!(
                result,
                ImportRecoveryInspection::Unsupported {
                    reason: UnsupportedReason::StorageIdentityUnavailable
                }
            ),
        }
        assert_eq!(bytes(&catalog, &root_path).await, before_root);
        assert_eq!(
            bytes(&catalog, &target.job.path(&catalog.root)).await,
            before_job
        );
    }
}

#[tokio::test]
async fn unowned_inspection_keeps_foreign_released_coordination_identities_strict() {
    let (catalog, recorded, target) = pending(1).await;
    let domain = catalog
        .root
        .repository_prefix(&format!("git-imports/{}", target.repository))
        .unwrap();
    released_read_lock(&catalog, &domain).await;
    let lease = GcFenceLease::acquire_sweep(catalog.root.store.inner(), &domain, TTL)
        .await
        .unwrap();
    lease.release().await.unwrap();
    recorded.census_hook.arm(lease, Change::ReleasedReadLock);
    recorded.writes.lock().unwrap().clear();
    let result = inspection(&catalog, &target).await;
    assert_eq!(recorded.census_hook.fired.load(Ordering::SeqCst), 1);
    assert_eq!(
        result,
        ImportRecoveryInspection::Unsupported {
            reason: UnsupportedReason::StorageIdentityUnavailable
        }
    );
    assert!(recorded.writes.lock().unwrap().is_empty());
}
