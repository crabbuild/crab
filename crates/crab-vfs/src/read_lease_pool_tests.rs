#![expect(clippy::unwrap_used)]

use super::*;
use crate::engine::{ReadSourceKey, VfsReadLease};

fn lease(path: &str) -> VfsReadLease {
    VfsReadLease::for_test(ReadSourceKey::BaseEmpty {
        generation: 1,
        overlay_version: 0,
        path: path.to_owned(),
    })
}

#[test]
fn pin_reuses_existing_lease() {
    let pool = ReadLeasePool::new(2, usize::MAX);
    drop(pool.insert_and_pin(1, lease("a.bin")));

    let pin = pool.pin(1).unwrap();

    assert_eq!(pin.lease().known_size(), Some(0));
    assert_eq!(pool.snapshot().hits, 1);
}

#[test]
fn pin_miss_does_not_insert() {
    let pool = ReadLeasePool::new(2, usize::MAX);

    assert!(pool.pin(1).is_none());

    assert_eq!(pool.snapshot().misses, 1);
    assert_eq!(pool.snapshot().entries, 0);
}

#[test]
fn insert_evicts_least_recent_unpinned_entry() {
    let pool = ReadLeasePool::new(2, usize::MAX);
    drop(pool.insert_and_pin(1, lease("a.bin")));
    drop(pool.insert_and_pin(2, lease("b.bin")));
    drop(pool.pin(1).unwrap());

    drop(pool.insert_and_pin(3, lease("c.bin")));

    assert!(pool.contains(1));
    assert!(!pool.contains(2));
    assert!(pool.contains(3));
}

#[test]
fn pinned_entries_can_temporarily_overflow_then_shrink_on_unpin() {
    let pool = ReadLeasePool::new(1, usize::MAX);
    let first = pool.insert_and_pin(1, lease("a.bin"));
    let second = pool.insert_and_pin(2, lease("b.bin"));

    assert_eq!(pool.snapshot().entries, 2);
    assert_eq!(pool.snapshot().temporary_overflows, 1);

    drop(first);
    drop(second);

    assert_eq!(pool.snapshot().entries, 1);
}

#[test]
fn explicit_evict_removes_entry_even_while_pin_is_alive() {
    let pool = ReadLeasePool::new(2, usize::MAX);
    let pin = pool.insert_and_pin(1, lease("a.bin"));

    pool.evict(1);

    assert!(!pool.contains(1));
    assert_eq!(pin.lease().known_size(), Some(0));
}

#[test]
fn invalidate_all_removes_cached_entries_even_while_pinned() {
    let pool = ReadLeasePool::new(4, usize::MAX);
    let first = pool.insert_and_pin(1, lease("a.bin"));
    drop(pool.insert_and_pin(2, lease("b.bin")));

    pool.invalidate_all();

    assert_eq!(first.lease().known_size(), Some(0));
    assert_eq!(
        pool.snapshot(),
        ReadLeasePoolSnapshot {
            entries: 0,
            max_entries: 4,
            estimated_bytes: 0,
            max_estimated_bytes: usize::MAX,
            pinned_entries: 0,
            active_pins: 0,
            temporary_overflows: 0,
            hits: 0,
            misses: 0,
            evictions: 2,
            stale_retries: 0,
        }
    );
}

#[test]
fn retired_pin_does_not_unpin_reinserted_entry() {
    for invalidate_all in [false, true] {
        let pool = ReadLeasePool::new(1, usize::MAX);
        let retired = pool.insert_and_pin(1, lease("old.bin"));
        if invalidate_all {
            pool.invalidate_all();
        } else {
            pool.evict(1);
        }
        let current = pool.insert_and_pin(1, lease("current.bin"));
        let other = pool.insert_and_pin(2, lease("other.bin"));

        drop(retired);

        assert!(
            pool.contains(1),
            "retired pin evicted an active replacement (invalidate_all={invalidate_all})"
        );
        assert_eq!(pool.snapshot().active_pins, 2);
        drop(current);
        assert!(!pool.contains(1));
        drop(other);
    }
}

#[test]
fn memory_budget_evicts_unpinned_entries() {
    let first = lease("a.bin");
    let pool = ReadLeasePool::new(10, first.estimated_bytes() + 1);
    drop(pool.insert_and_pin(1, first));

    drop(pool.insert_and_pin(2, lease("b.bin")));

    assert_eq!(pool.snapshot().entries, 1);
}

#[test]
fn snapshot_reports_runtime_counters_and_pins() {
    let pool = ReadLeasePool::new(2, 4096);
    let first = pool.insert_and_pin(1, lease("a.bin"));

    drop(pool.pin(1).unwrap());
    assert!(pool.pin(2).is_none());
    pool.record_stale_retry();

    let pinned = pool.snapshot();
    assert_eq!(pinned.entries, 1);
    assert_eq!(pinned.max_entries, 2);
    assert_eq!(pinned.max_estimated_bytes, 4096);
    assert_eq!(pinned.pinned_entries, 1);
    assert_eq!(pinned.active_pins, 1);
    assert_eq!(pinned.hits, 1);
    assert_eq!(pinned.misses, 1);
    assert_eq!(pinned.stale_retries, 1);

    drop(first);
    pool.evict(1);

    let evicted = pool.snapshot();
    assert_eq!(evicted.entries, 0);
    assert_eq!(evicted.evictions, 1);
}
