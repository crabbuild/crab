use super::*;

#[test]
fn shrinking_releases_only_the_excess_until_drop() {
    let budget = ResidentBudget::new(1024, Arc::new(crate::NoopMetrics));
    let mut reservation = budget.reserve(512).unwrap();
    reservation.shrink_to(64);
    let shrunk = budget.used();
    reservation.shrink_to(256);
    let regrown = budget.used();
    drop(reservation);
    assert_eq!(
        (shrunk, regrown, budget.used()),
        (64 + OWNER_BYTES, 64 + OWNER_BYTES, 0)
    );
}

#[test]
fn returned_clones_and_slices_retain_the_byte_reservation() {
    let budget = ResidentBudget::new(1024, Arc::new(crate::NoopMetrics));
    let bytes = budget
        .reserve(32)
        .unwrap()
        .bind(Bytes::from(vec![1; 32]))
        .unwrap();
    let clone = bytes.clone();
    let slice = clone.slice(2..4);
    drop(bytes);
    drop(clone);
    assert_eq!(budget.used(), 32 + OWNER_BYTES);
    drop(slice);
    assert_eq!(budget.used(), 0);
}

#[test]
fn holding_output_cannot_deadlock_a_second_admission() {
    let budget = ResidentBudget::new(160, Arc::new(crate::NoopMetrics));
    let held = budget.reserve(32).unwrap();
    assert!(matches!(
        budget.reserve(1),
        Err(Error::LimitExceeded {
            limit: "resident read bytes",
            maximum: 160,
            ..
        })
    ));
    drop(held);
    assert!(budget.reserve(32).is_ok());
}

struct CachedOwners(std::sync::Mutex<Vec<ReadReservation>>);

impl Reclaim for CachedOwners {
    fn reclaim(&self) -> usize {
        let mut owners = self.0.lock().unwrap();
        let evicted = owners.len();
        owners.clear();
        evicted
    }
}

#[test]
fn active_admission_evicts_cached_owners_and_speculation_does_not() {
    let budget = ResidentBudget::new(2 * (64 + OWNER_BYTES), Arc::new(crate::NoopMetrics));
    let cached = Arc::new(CachedOwners(std::sync::Mutex::new(vec![
        budget.reserve(64).unwrap(),
    ])));
    budget.reclaim_from(&cached);
    let _active = budget.reserve(64).unwrap();
    let speculation = budget.try_reserve(64).is_err();
    let retained = cached.0.lock().unwrap().len();
    let admission = budget.reserve(64).is_ok();
    assert_eq!(
        (
            speculation,
            retained,
            admission,
            cached.0.lock().unwrap().len()
        ),
        (true, 1, true, 0)
    );
}

#[test]
fn small_buffers_charge_owner_overhead_and_overflow_is_rejected() {
    let budget = ResidentBudget::new(3 * (1 + OWNER_BYTES), Arc::new(crate::NoopMetrics));
    let held = (0..3)
        .map(|_| budget.reserve(1).unwrap())
        .collect::<Vec<_>>();
    assert!(budget.reserve(1).is_err());
    assert!(budget.reserve(usize::MAX).is_err());
    drop(held);
    assert_eq!(budget.used(), 0);
}

#[tokio::test]
async fn a_large_part_waits_for_room_and_a_small_one_passes() {
    let room = Room::new(1024 * SMALL_SHARE);
    let cancellation = CancellationToken::new();
    // More than the whole room counts as all of it.
    let held = room.take(u64::MAX, &cancellation).await.unwrap();
    assert!(held.is_some());
    assert!(room.take(1024, &cancellation).await.unwrap().is_none());
    let mut waiting = std::pin::pin!(room.take(1025, &cancellation));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    drop(held);
    assert!(waiting.await.unwrap().is_some());
}

#[tokio::test]
async fn a_cancelled_part_stops_waiting_for_room() {
    let room = Room::new(1024 * SMALL_SHARE);
    let cancellation = CancellationToken::new();
    let _held = room.take(u64::MAX, &cancellation).await.unwrap();
    cancellation.cancel();
    let waited = room.take(u64::MAX, &cancellation).await;
    assert!(matches!(waited, Err(Error::Cancelled)));
}
