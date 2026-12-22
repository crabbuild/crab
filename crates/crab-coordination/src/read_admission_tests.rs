use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use object_store::ObjectStore;
use object_store::memory::InMemory;

use super::*;

fn memory_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

async fn admit(ticket: &mut ReadAdmissionTicket, capacity: usize) -> bool {
    for _ in 0..capacity {
        if ticket.try_admit().await.unwrap() {
            return true;
        }
    }
    false
}

async fn admit_fixed(ticket: &mut FixedSlotAdmissionTicket, capacity: usize) -> bool {
    for _ in 0..capacity {
        if ticket.try_admit().await.unwrap() {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn contention_hint_observes_only_held_slots_in_the_same_repository() {
    let store = memory_store();
    let mut reader = ReadAdmissionTicket::new(
        &store,
        "org/repo",
        DEFAULT_READ_ADMISSION_CAPACITY,
        DEFAULT_READ_ADMISSION_TTL,
    )
    .unwrap();
    assert!(reader.try_admit().await.unwrap());
    assert!(
        ReadAdmissionTicket::readers_active(&store, "org/repo")
            .await
            .unwrap()
    );
    assert!(
        !ReadAdmissionTicket::readers_active(&store, "org/other")
            .await
            .unwrap()
    );
    reader.renew().await.unwrap();
    reader.release().await.unwrap();
    assert!(
        !ReadAdmissionTicket::readers_active(&store, "org/repo")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn capacity_is_bounded_and_reusable() {
    let store = memory_store();
    let ttl = Duration::from_secs(60);
    let mut first = ReadAdmissionTicket::new(&store, "org/repo", 2, ttl).unwrap();
    let mut second = ReadAdmissionTicket::new(&store, "org/repo", 2, ttl).unwrap();
    let mut blocked = ReadAdmissionTicket::new(&store, "org/repo", 2, ttl).unwrap();

    assert!(admit(&mut first, 2).await);
    assert!(admit(&mut second, 2).await);
    assert!(!admit(&mut blocked, 2).await);

    first.release().await.unwrap();
    assert!(admit(&mut blocked, 2).await);
    second.release().await.unwrap();
    blocked.release().await.unwrap();
}

#[tokio::test]
async fn named_admission_classes_do_not_share_slots() {
    let store = memory_store();
    let ttl = Duration::from_secs(60);
    let mut reads = FixedSlotAdmissionTicket::new(&store, "root", "reads", 1, ttl).unwrap();
    let mut transfers = FixedSlotAdmissionTicket::new(&store, "root", "transfers", 1, ttl).unwrap();

    assert!(admit_fixed(&mut reads, 1).await);
    assert!(admit_fixed(&mut transfers, 1).await);

    reads.release().await.unwrap();
    transfers.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_readers_never_exceed_capacity() {
    const CAPACITY: usize = 4;
    let store = memory_store();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let workers = (0..20)
        .map(|_| {
            let store = Arc::clone(&store);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                let mut ticket =
                    ReadAdmissionTicket::new(&store, "org/repo", CAPACITY, Duration::from_secs(60))
                        .unwrap();
                while !ticket.try_admit().await.unwrap() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                let readers = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(readers, Ordering::SeqCst);
                assert!(readers <= CAPACITY);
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
    .expect("all readers should eventually acquire a slot");

    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(peak.load(Ordering::SeqCst), CAPACITY);
}

#[tokio::test]
async fn explicit_probe_cannot_expand_capacity_or_switch_a_held_slot() {
    let store = memory_store();
    let ttl = Duration::from_secs(60);
    let mut ticket = FixedSlotAdmissionTicket::new(&store, "root", "transfers", 2, ttl).unwrap();
    assert!(matches!(
        ticket.try_admit_slot(2).await,
        Err(CoordinationError::Configuration { .. })
    ));
    assert!(ticket.try_admit_slot(1).await.unwrap());
    assert!(!ticket.try_admit_slot(0).await.unwrap());
    assert!(ticket.try_admit_slot(1).await.unwrap());
    ticket.release().await.unwrap();
}
