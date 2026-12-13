use super::*;
use futures_util::StreamExt;
use object_store::ObjectStoreExt;
use object_store::memory::InMemory;
use std::sync::atomic::{AtomicUsize, Ordering};

fn memory_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

fn contender(store: &Arc<dyn ObjectStore>, capacity: usize, ttl: Duration) -> PushAdmissionTicket {
    PushAdmissionTicket::new(store, "org/repo", capacity, ttl).unwrap()
}

#[tokio::test]
async fn capacity_is_bounded_without_per_writer_objects() {
    let store = memory_store();
    let mut admitted = Vec::new();
    for _ in 0..5 {
        let mut ticket = contender(&store, 5, Duration::from_secs(60));
        assert!(ticket.try_admit().await.unwrap());
        admitted.push(ticket);
    }
    let mut blocked = contender(&store, 5, Duration::from_secs(60));

    assert!(!blocked.try_admit().await.unwrap());
    assert_eq!(blocked.occupied_slots(), 5);
    assert_eq!(
        store
            .list(Some(&Path::from(
                push_admission_prefix("org/repo").unwrap()
            )))
            .count()
            .await,
        6
    );

    admitted.pop().unwrap().release().await.unwrap();
    assert!(blocked.try_admit().await.unwrap());
    blocked.release().await.unwrap();
    for ticket in admitted {
        ticket.release().await.unwrap();
    }
}

#[tokio::test]
async fn weighted_contender_releases_partial_reservation() {
    let store = memory_store();
    let mut first =
        PushAdmissionTicket::new_weighted(&store, "org/repo", 5, 3, Duration::from_secs(60))
            .unwrap();
    assert!(first.try_admit().await.unwrap());
    let mut blocked =
        PushAdmissionTicket::new_weighted(&store, "org/repo", 5, 3, Duration::from_secs(60))
            .unwrap();
    assert!(!blocked.try_admit().await.unwrap());
    let mut light = contender(&store, 5, Duration::from_secs(60));

    assert!(light.try_admit().await.unwrap());

    light.release().await.unwrap();
    first.release().await.unwrap();
}

#[tokio::test]
async fn global_and_repository_fences_are_released_with_admission() {
    let store = memory_store();
    let ttl = Duration::from_secs(60);
    let mut ticket = PushAdmissionTicket::new_weighted_with_global(
        &store,
        "org/repo",
        Some("bucket"),
        1,
        1,
        ttl,
    )
    .unwrap();
    assert!(ticket.try_admit().await.unwrap());

    assert!(matches!(
        GcFenceLease::acquire_sweep(&store, "bucket", ttl).await,
        Err(CoordinationError::GcFenceHeld { .. })
    ));
    assert!(matches!(
        GcFenceLease::acquire_sweep(&store, "org/repo", ttl).await,
        Err(CoordinationError::GcFenceHeld { .. })
    ));

    ticket.release().await.unwrap();
    GcFenceLease::acquire_sweep(&store, "bucket", ttl)
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
    GcFenceLease::acquire_sweep(&store, "org/repo", ttl)
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
}

#[tokio::test]
async fn capacity_only_ticket_leaves_gc_authority_to_caller() {
    let store = memory_store();
    let ttl = Duration::from_secs(60);
    let mut ticket =
        PushAdmissionTicket::new_weighted_with_existing_fences(&store, "org/repo", 1, 1, ttl)
            .unwrap();

    assert!(ticket.try_admit().await.unwrap());
    let sweep = GcFenceLease::acquire_sweep(&store, "org/repo", ttl)
        .await
        .unwrap();

    sweep.release().await.unwrap();
    ticket.release().await.unwrap();
}

#[tokio::test]
async fn blocked_contender_samples_backend_clock_once() {
    let store = memory_store();
    let mut active = contender(&store, 1, Duration::from_secs(60));
    assert!(active.try_admit().await.unwrap());
    let mut blocked = contender(&store, 1, Duration::from_secs(60));
    assert!(!blocked.try_admit().await.unwrap());
    let clock = Path::from(format!(
        "{}/clock",
        push_admission_prefix("org/repo").unwrap()
    ));
    store.delete(&clock).await.unwrap();

    assert!(!blocked.try_admit().await.unwrap());
    assert!(matches!(
        store.head(&clock).await,
        Err(object_store::Error::NotFound { .. })
    ));

    active.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_contenders_never_exceed_capacity() {
    const CAPACITY: usize = 5;
    let store = memory_store();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let workers = (0..40)
        .map(|_| {
            let store = Arc::clone(&store);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                let mut ticket = contender(&store, CAPACITY, Duration::from_secs(60));
                while !ticket.try_admit().await.unwrap() {
                    tokio::task::yield_now().await;
                }
                let admitted = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(admitted, Ordering::SeqCst);
                assert!(admitted <= CAPACITY);
                tokio::time::sleep(Duration::from_millis(2)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                ticket.release().await.unwrap();
            })
        })
        .collect::<Vec<_>>();

    tokio::time::timeout(Duration::from_secs(10), async {
        for worker in workers {
            worker.await.unwrap();
        }
    })
    .await
    .expect("all contenders should eventually acquire a slot");

    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(peak.load(Ordering::SeqCst), CAPACITY);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_weighted_contenders_never_exceed_capacity() {
    const CAPACITY: usize = 5;
    let store = memory_store();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let workers = [1, 2, 3, 4, 5, 1, 2, 3]
        .into_iter()
        .map(|required_slots| {
            let store = Arc::clone(&store);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                let mut ticket = PushAdmissionTicket::new_weighted(
                    &store,
                    "org/repo",
                    CAPACITY,
                    required_slots,
                    Duration::from_secs(60),
                )
                .unwrap();
                while !ticket.try_admit().await.unwrap() {
                    tokio::task::yield_now().await;
                }
                let admitted = active.fetch_add(required_slots, Ordering::SeqCst) + required_slots;
                peak.fetch_max(admitted, Ordering::SeqCst);
                assert!(admitted <= CAPACITY);
                tokio::time::sleep(Duration::from_millis(2)).await;
                active.fetch_sub(required_slots, Ordering::SeqCst);
                ticket.release().await.unwrap();
            })
        })
        .collect::<Vec<_>>();

    tokio::time::timeout(Duration::from_secs(10), async {
        for worker in workers {
            worker.await.unwrap();
        }
    })
    .await
    .expect("all weighted contenders should eventually acquire their slots");

    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert!(peak.load(Ordering::SeqCst) <= CAPACITY);
}

#[tokio::test]
async fn expired_slot_does_not_reduce_capacity() {
    let store = memory_store();
    let mut abandoned = contender(&store, 1, Duration::from_secs(1));
    assert!(abandoned.try_admit().await.unwrap());
    std::mem::forget(abandoned);
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let mut successor = contender(&store, 1, Duration::from_secs(1));

    assert!(successor.try_admit().await.unwrap());
    successor.release().await.unwrap();
}

#[tokio::test]
async fn release_leaves_reusable_tombstone() {
    let store = memory_store();
    let mut ticket = contender(&store, 1, Duration::from_secs(60));
    assert!(ticket.try_admit().await.unwrap());
    let path = Path::from(push_admission_slot_path(
        &push_admission_prefix("org/repo").unwrap(),
        0,
    ));

    ticket.release().await.unwrap();

    let body = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert!(
        deserialize_payload(path.as_ref(), &body)
            .unwrap()
            .is_released()
    );
}

#[tokio::test]
async fn cooldown_leaves_owned_slot_live_for_backend_retry_window() {
    let store = memory_store();
    let mut ticket = contender(&store, 1, Duration::from_secs(60));
    assert!(ticket.try_admit().await.unwrap());
    let path = Path::from(push_admission_slot_path(
        &push_admission_prefix("org/repo").unwrap(),
        0,
    ));

    ticket.cool_down(Duration::from_secs(2)).await.unwrap();

    let body = store.get(&path).await.unwrap().bytes().await.unwrap();
    let payload = deserialize_payload(path.as_ref(), &body).unwrap();
    assert_eq!((payload.is_released(), payload.lease_secs), (false, 2));
    crate::push_lock::release_if_holder(&store, path.as_ref(), &payload.holder)
        .await
        .unwrap();
}

#[tokio::test]
async fn previous_holder_cannot_renew_reacquired_slot() {
    let store = memory_store();
    let mut previous = contender(&store, 1, Duration::from_secs(60));
    assert!(previous.try_admit().await.unwrap());
    let path = previous.leases[0].0.clone();
    crate::push_lock::release_if_holder(&store, &path, &previous.holder)
        .await
        .unwrap();
    let mut current = contender(&store, 1, Duration::from_secs(60));
    assert!(current.try_admit().await.unwrap());

    assert!(matches!(
        previous.renew().await,
        Err(CoordinationError::NotFound { .. })
    ));

    previous.released = true;
    current.release().await.unwrap();
}

#[tokio::test]
async fn stale_release_does_not_clear_reacquired_slot() {
    let store = memory_store();
    let mut previous = contender(&store, 1, Duration::from_secs(60));
    assert!(previous.try_admit().await.unwrap());
    let path = previous.leases[0].0.clone();
    crate::push_lock::release_if_holder(&store, &path, &previous.holder)
        .await
        .unwrap();
    let mut current = contender(&store, 1, Duration::from_secs(60));
    assert!(current.try_admit().await.unwrap());

    previous.release().await.unwrap();
    current.renew().await.unwrap();
    current.release().await.unwrap();
}

#[test]
fn slot_prefix_is_repository_scoped() {
    assert_eq!(
        push_admission_prefix("org/repo").unwrap(),
        "org/repo/locks/internal/push-admission/slots"
    );
}
