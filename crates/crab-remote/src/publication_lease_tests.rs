//! Ref lease admission overlaps backend round trips and drains every claim on every exit.

use super::*;
use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use object_store::{
    memory::InMemory,
    throttle::{ThrottleConfig, ThrottledStore},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Requests {
    started: AtomicUsize,
    active: AtomicUsize,
    maximum: AtomicUsize,
    cancel_at: Option<(usize, CancellationToken)>,
}

impl StorageObserver for Requests {
    fn started(&self, _: StorageOperation) {
        let started = self.started.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some((threshold, cancel)) = &self.cancel_at
            && started == *threshold
        {
            cancel.cancel();
        }
        let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
        self.maximum.fetch_max(active, Ordering::Relaxed);
    }

    fn finished(&self, _: StorageObservation) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Requests {
    /// Assert that lease I/O since the last check overlapped within the bound
    /// and that nothing still runs, or starts later, on behalf of the call.
    async fn assert_drained(&self) {
        assert_eq!(
            self.active.load(Ordering::Relaxed),
            0,
            "a request outlived the call"
        );
        let maximum = self.maximum.swap(0, Ordering::Relaxed);
        assert!(maximum > 1, "lease requests stayed serial");
        assert!(
            maximum <= REF_LEASE_CONCURRENCY,
            "{maximum} lease requests overlapped"
        );
        // A lease dropped instead of released would release later from a spawned task.
        let settled = self.started.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            self.started.load(Ordering::Relaxed),
            settled,
            "lease cleanup ran after the call returned"
        );
    }
}

fn fixture(requests: &Arc<Requests>) -> (Store, StoreLayout<Store>) {
    let backend = ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig {
            wait_get_per_call: Duration::from_millis(5),
            wait_put_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let store = Store::new(Arc::new(backend)).with_storage_observer(requests.clone());
    let layout = StoreLayout::new(store.clone(), "repositories/ref-leases".to_owned());
    (store, layout)
}

/// More refs than two claim windows.
fn names() -> Vec<String> {
    (0..=2 * REF_LEASE_CONCURRENCY)
        .map(|i| format!("refs/heads/branch-{i:04}"))
        .collect()
}

fn options(wait: Duration, renewal_interval: Option<Duration>) -> LeaseOptions {
    LeaseOptions {
        ttl: TTL,
        wait,
        renewal_interval,
    }
}

async fn assert_free(store: &Store, layout: &StoreLayout<Store>, names: &[String]) {
    let leases = acquire_ref_leases(
        store,
        layout,
        names.to_vec(),
        options(Duration::ZERO, None),
        &CancellationToken::new(),
    )
    .await
    .expect("every ref lease is free once the call returns");
    leases.release().await;
}

#[derive(Clone, Copy, Debug)]
enum Exit {
    Release,
    ReleaseAfterCommit,
    FenceHeld,
    FenceCancelled,
}

#[tokio::test(flavor = "multi_thread")]
async fn admitted_leases_overlap_claims_and_drain_on_every_exit() {
    for (exit, renewal_interval) in [
        (Exit::Release, None),
        (Exit::ReleaseAfterCommit, Some(TTL / 3)),
        (Exit::FenceHeld, Some(TTL / 3)),
        (Exit::FenceCancelled, None),
    ] {
        let requests = Arc::new(Requests::default());
        let (store, layout) = fixture(&requests);
        let names = names();
        let cancel = CancellationToken::new();
        let options = options(Duration::ZERO, renewal_interval);
        let leases = acquire_ref_leases(&store, &layout, names.clone(), options, &cancel)
            .await
            .unwrap();
        assert!(leases.holders().keys().eq(names.iter()), "{exit:?}");
        assert_eq!(
            leases.renewing_ref_count(),
            renewal_interval.map_or(0, |_| names.len())
        );
        requests.assert_drained().await;

        let sweep = match exit {
            Exit::FenceHeld => Some(
                GcFenceLease::acquire_sweep(store.inner(), layout.repo_prefix(), TTL)
                    .await
                    .unwrap(),
            ),
            _ => None,
        };
        requests.maximum.store(0, Ordering::Relaxed);
        match exit {
            Exit::Release => leases.release().await,
            Exit::ReleaseAfterCommit => leases.release_after_commit().await,
            Exit::FenceHeld => assert!(matches!(
                leases
                    .with_gc_fences(&store, &layout, options, &cancel)
                    .await,
                Err(Error::Coordination(CoordinationError::GcFenceHeld { .. }))
            )),
            Exit::FenceCancelled => {
                cancel.cancel();
                assert!(matches!(
                    leases
                        .with_gc_fences(&store, &layout, options, &cancel)
                        .await,
                    Err(Error::Cancelled)
                ));
            }
        }
        requests.assert_drained().await;
        if let Some(sweep) = sweep {
            sweep.release().await.unwrap();
        }
        assert_free(&store, &layout, &names).await;
    }
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    Contention,
    Timeout,
    InvalidRef,
    Cancelled,
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_admission_drains_in_flight_claims_before_returning() {
    for failure in [
        Failure::Contention,
        Failure::Timeout,
        Failure::InvalidRef,
        Failure::Cancelled,
    ] {
        let cancel = CancellationToken::new();
        let requests = Arc::new(Requests {
            cancel_at: matches!(failure, Failure::Cancelled).then(|| (8, cancel.clone())),
            ..Default::default()
        });
        let (store, layout) = fixture(&requests);
        let names = names();
        // The middle ref fails while claims on both sides of it are in flight.
        let middle = &names[REF_LEASE_CONCURRENCY];
        let blocker = match failure {
            Failure::Contention | Failure::Timeout => Some(
                PushLock::acquire_ref(store.inner(), layout.repo_prefix(), middle, TTL)
                    .await
                    .unwrap(),
            ),
            Failure::InvalidRef | Failure::Cancelled => None,
        };
        let mut requested = names.clone();
        if matches!(failure, Failure::InvalidRef) {
            requested.push(format!("{middle}..invalid"));
        }
        let wait = match failure {
            Failure::Timeout => Duration::from_millis(300),
            _ => Duration::ZERO,
        };
        requests.maximum.store(0, Ordering::Relaxed);

        let result = acquire_ref_leases(&store, &layout, requested, options(wait, None), &cancel)
            .await
            .map(|leases| leases.len());

        match (failure, result) {
            (
                Failure::Contention | Failure::Timeout,
                Err(Error::Coordination(CoordinationError::PushLockHeld { .. })),
            )
            | (
                Failure::InvalidRef,
                Err(Error::Coordination(CoordinationError::Configuration { .. })),
            )
            | (Failure::Cancelled, Err(Error::Cancelled)) => {}
            (failure, result) => panic!("{failure:?} admission returned {result:?}"),
        }
        requests.assert_drained().await;
        if let Some(blocker) = blocker {
            blocker.release().await.unwrap();
        }
        assert_free(&store, &layout, &names).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn visible_commit_reclaims_a_stale_holder_inside_overlapping_admission() {
    use crab_metadata::{manifest_store, manifests::Manifest, ref_journal::RefJournalEdit};

    let requests = Arc::new(Requests::default());
    let (store, layout) = fixture(&requests);
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .unwrap();
    manifest_store::create_manifest(
        &store,
        &layout,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    let names = names();
    let stale_name = &names[REF_LEASE_CONCURRENCY];
    // The stale writer committed under its lease and stopped before releasing it.
    let stale = PushLock::acquire_ref(store.inner(), layout.repo_prefix(), stale_name, TTL)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let snapshot = manifest_store::read_repository_snapshot(&store, &layout)
        .await
        .unwrap();
    crab_write::journal::commit_edits(
        &store,
        &layout,
        &snapshot,
        vec![RefJournalEdit {
            ref_name: stale_name.clone(),
            old_oid: None,
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: Some(stale.holder().to_owned()),
            visibility_evidence_hash: None,
        }],
        None,
        vec![],
        vec![],
        crab_write::journal::CommitOptions::new(TTL, &cancel),
    )
    .await
    .unwrap();

    let leases = acquire_ref_leases(
        &store,
        &layout,
        names.clone(),
        options(Duration::ZERO, None),
        &cancel,
    )
    .await
    .unwrap();

    let announced = PushLock::ref_successor_was_announced(
        store.inner(),
        layout.repo_prefix(),
        stale_name,
        stale.holder(),
    )
    .await
    .unwrap();
    assert_eq!((leases.len(), announced), (names.len(), true));
    leases.release().await;
}

fn upload_pin(epoch: u64) -> PublicationPin {
    PublicationPin {
        repository: "0195d7c0-0000-7000-8000-000000000001".parse().unwrap(),
        epoch,
        attempt: format!("{:032x}", rand::random::<u128>()).parse().unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_overlapping_writers_on_one_owner_share_gc_claims() {
    let (store, layout) = fixture(&Arc::new(Requests::default()));
    let owner = OwnerAdmission::default();
    let cancel = CancellationToken::new();
    let barrier = &tokio::sync::Barrier::new(2);
    let run = |name: &str| {
        owner.run(
            &layout,
            upload_pin(1),
            [name.to_owned()],
            TTL,
            &cancel,
            |writers, scope| async move {
                let holder = writers.upload.as_ref().unwrap().pin.attempt;
                barrier.wait().await;
                assert!(!scope.is_cancelled());
                Ok::<_, Error>(holder)
            },
        )
    };
    let (one, two) = tokio::join!(run("refs/heads/a"), run("refs/heads/b"));
    let holder = one.unwrap();
    assert_eq!(holder, two.unwrap());
    owner
        .run(
            &layout,
            upload_pin(1),
            ["refs/heads/a".to_owned()],
            TTL,
            &cancel,
            |writers, _| async move {
                assert_ne!(holder, writers.upload.as_ref().unwrap().pin.attempt);
                Ok::<_, Error>(())
            },
        )
        .await
        .unwrap();
    for domain in [layout.global_prefix(), layout.repo_prefix()] {
        GcFenceLease::acquire_sweep(store.inner(), domain, TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_pin_outlives_the_publications_that_borrow_it() {
    let (store, layout) = fixture(&Arc::new(Requests::default()));
    let pin = LogPin::acquire(&layout, upload_pin(1)).await.unwrap();
    drop(pin.writers());
    let gate = Duration::from_millis(500);
    for domain in [layout.global_prefix(), layout.repo_prefix()] {
        let blocked = GcFenceLease::acquire_sweep(store.inner(), domain, gate).await;
        assert!(blocked.is_err());
    }
    // A later owner finds the log through this pin.
    let global = layout.global_prefix();
    let repository = upload_pin(1).repository;
    let displaced = PublicationPin::displaced(store.inner(), global, repository, 2);
    assert_eq!(displaced.await.unwrap().len(), 1);
    pin.release().await;
    for domain in [layout.global_prefix(), layout.repo_prefix()] {
        let sweep = GcFenceLease::acquire_sweep(store.inner(), domain, TTL).await;
        // The gate that waits here is what the owner has to notice.
        assert!(pin.blocks_gate().await.unwrap());
        sweep.unwrap().release().await.unwrap();
    }
    assert!(!pin.blocks_gate().await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn admission_isolates_epoch_changes_and_borrower_cancellation() {
    let (_, layout) = fixture(&Arc::new(Requests::default()));
    let owner = OwnerAdmission::default();
    let cancel = CancellationToken::new();
    let (owner, layout, cancel) = (&owner, &layout, &cancel);
    owner
        .run(
            layout,
            upload_pin(1),
            ["refs/heads/a".to_owned()],
            TTL,
            cancel,
            |first, scope| async move {
                let cancelled = CancellationToken::new();
                let cancelled = &cancelled;
                let first_holder = first.upload.as_ref().unwrap().pin.attempt;
                owner
                    .run(
                        layout,
                        upload_pin(1),
                        ["refs/heads/b".to_owned()],
                        TTL,
                        cancelled,
                        |second, child| async move {
                            assert_eq!(first_holder, second.upload.as_ref().unwrap().pin.attempt);
                            cancelled.cancel();
                            assert!(child.is_cancelled());
                            Ok::<_, Error>(())
                        },
                    )
                    .await?;
                assert!(!scope.is_cancelled());
                owner
                    .run(
                        layout,
                        upload_pin(2),
                        ["refs/heads/c".to_owned()],
                        TTL,
                        cancel,
                        |third, _| async move {
                            assert_ne!(
                                first.upload.as_ref().unwrap().pin.attempt,
                                third.upload.as_ref().unwrap().pin.attempt
                            );
                            Ok::<_, Error>(())
                        },
                    )
                    .await
            },
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_upload_cleanup_preserves_uncertain_decisions_and_closes_lent_writers() {
    let (store, layout) = fixture(&Arc::new(Requests::default()));
    let owner = OwnerAdmission::default();
    let cancel = CancellationToken::new();
    let decision = upload_pin(1);
    let mut lent = None;
    let result = owner
        .run(
            &layout,
            upload_pin(1),
            ["refs/heads/a".to_owned()],
            TTL,
            &cancel,
            |writers, _| {
                lent = Some(writers.clone());
                async move {
                    writers.pin_publication(decision).await?;
                    Err::<(), _>(Error::Cancelled)
                }
            },
        )
        .await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(
        lent.take()
            .unwrap()
            .pin_publication(upload_pin(1))
            .await
            .is_err()
    );
    for domain in [layout.repo_prefix(), layout.global_prefix()] {
        assert_eq!(
            PublicationPin::displaced(store.inner(), domain, decision.repository, 2)
                .await
                .unwrap(),
            vec![decision]
        );
        assert!(
            GcFenceLease::acquire_sweep(store.inner(), domain, TTL)
                .await
                .is_err()
        );
    }
    decision
        .retire_pair(store.inner(), layout.global_prefix(), layout.repo_prefix())
        .await
        .unwrap();
    for domain in [layout.repo_prefix(), layout.global_prefix()] {
        GcFenceLease::acquire_sweep(store.inner(), domain, TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn renewable_cleanup_requires_a_confirmed_commit() {
    let requests = Arc::new(Requests::default());
    let (store, layout) = fixture(&requests);
    let cancel = CancellationToken::new();
    let run = async |committed: bool| {
        let requests = &requests;
        with_leases(
            &store,
            &layout,
            ["refs/heads/a".to_owned()],
            TTL,
            &cancel,
            |writers, _| async move {
                if committed {
                    writers.mark_committed();
                }
                // Git can report a rejection inside a successful HTTP response.
                requests.started.store(0, Ordering::Relaxed);
                Ok::<_, Error>(())
            },
        )
        .await
        .unwrap();
        requests.started.load(Ordering::Relaxed)
    };
    let conservative = run(false).await;
    let rooted = run(true).await;
    assert_eq!(conservative, rooted + 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_complete_live_group_can_take_the_upload_pair_for_recovery() {
    let requests = Arc::new(Requests::default());
    let (store, layout) = fixture(&requests);
    let owner = OwnerAdmission::default();
    let cancel = CancellationToken::new();
    let first = upload_pin(1);
    let decision = upload_pin(1);
    let (owner, layout, cancel, requests) = (&owner, &layout, &cancel, &requests);
    let outcome = owner
        .run(
            layout,
            first,
            ["refs/heads/a".into()],
            TTL,
            cancel,
            |a, _| async move {
                owner
                    .run(
                        layout,
                        upload_pin(1),
                        ["refs/heads/b".into()],
                        TTL,
                        cancel,
                        |b, _| async move {
                            assert_eq!(owner.take_group_pin(&[&a], decision), None);
                            assert_eq!(owner.take_group_pin(&[&a, &a.clone()], decision), None);
                            assert_eq!(owner.take_group_pin(&[&a, &b], upload_pin(2)), None);
                            let before = requests.started.load(Ordering::Relaxed);
                            assert_eq!(owner.take_group_pin(&[&b, &a], decision), Some(first));
                            assert_eq!(requests.started.load(Ordering::Relaxed), before);
                            assert_eq!(owner.take_group_pin(&[&a, &b], decision), None);
                            assert!(a.pin_publication(decision).await.is_err());
                            owner
                                .run(
                                    layout,
                                    upload_pin(1),
                                    ["refs/heads/c".into()],
                                    TTL,
                                    cancel,
                                    |c, _| async move {
                                        assert_ne!(c.upload.as_ref().unwrap().pin, first);
                                        Ok::<_, Error>(())
                                    },
                                )
                                .await?;
                            // No definitive reply. Draining every borrower must leave both pins.
                            Err::<(), _>(Error::Cancelled)
                        },
                    )
                    .await
            },
        )
        .await;
    assert!(matches!(outcome, Err(Error::Cancelled)));
    for domain in [layout.repo_prefix(), layout.global_prefix()] {
        assert_eq!(
            PublicationPin::displaced(store.inner(), domain, first.repository, 2)
                .await
                .unwrap(),
            vec![first]
        );
        assert!(
            GcFenceLease::acquire_sweep(store.inner(), domain, TTL)
                .await
                .is_err()
        );
    }
    first
        .retire_pair(store.inner(), layout.global_prefix(), layout.repo_prefix())
        .await
        .unwrap();
    for domain in [layout.repo_prefix(), layout.global_prefix()] {
        GcFenceLease::acquire_sweep(store.inner(), domain, TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_committed_native_pushes_hand_off_the_same_owners_branch_lease() {
    use object_store::ObjectStoreExt;
    #[derive(Debug, thiserror::Error)]
    enum Failure {
        #[error(transparent)]
        Remote(#[from] Error),
        #[error(transparent)]
        Metadata(#[from] crab_metadata::error::MetadataError),
    }
    let (store, layout) = fixture(&Arc::new(Requests::default()));
    let owners = [OwnerAdmission::default(), OwnerAdmission::default()];
    let shutdown = CancellationToken::new();
    let workers = tokio_util::task::TaskTracker::new();
    let name = "refs/heads/main";
    let path = object_store::path::Path::from(
        crab_coordination::push_lock_path(layout.repo_prefix(), name).unwrap(),
    );
    let (store, path) = (&store, &path);
    let publish = async |owner: usize, epoch, committed: bool| {
        let plan = "a".repeat(64);
        let branch = NativeBranch {
            name,
            plan: &plan,
            ttl: TTL,
            shutdown: &shutdown,
            workers: &workers,
        };
        owners[owner]
            .run_branch(
                &layout,
                upload_pin(epoch),
                branch,
                &CancellationToken::new(),
                |writers, _| async move {
                    let bytes = store
                        .inner()
                        .get(path)
                        .await
                        .unwrap()
                        .bytes()
                        .await
                        .unwrap();
                    let record: crab_coordination::PushLockPayload =
                        serde_json::from_slice(&bytes).unwrap();
                    assert!(record.expires_at > 0);
                    if committed {
                        writers.mark_committed();
                    }
                    Ok::<_, Failure>(record.holder)
                },
            )
            .await
            .unwrap()
    };
    let first = publish(0, 1, true).await;
    assert!(matches!(
        PushLock::acquire_ref(store.inner(), layout.repo_prefix(), name, TTL).await,
        Err(CoordinationError::PushLockHeld { .. })
    ));
    assert_eq!(first, publish(0, 1, true).await);
    let next = publish(0, 2, true).await;
    assert_ne!(first, next);
    assert_ne!(next, publish(1, 2, false).await);
    assert!(
        !PushLock::ref_lease_is_claimed(store.inner(), layout.repo_prefix(), name)
            .await
            .unwrap()
    );
    publish(1, 2, true).await;
    assert_free(store, &layout, &[name.to_owned()]).await;
    publish(1, 2, true).await;
    shutdown.cancel();
    workers.close();
    workers.wait().await;
    assert!(
        !PushLock::ref_lease_is_claimed(store.inner(), layout.repo_prefix(), name)
            .await
            .unwrap()
    );
}
