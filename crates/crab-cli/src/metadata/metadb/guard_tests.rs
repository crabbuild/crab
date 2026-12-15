use std::sync::Arc;

use object_store::ObjectStore;
use object_store::memory::InMemory;

use super::*;
use crate::metadata::metadb::{MetaDb, MetaDbConfig};

/// Compile-time guarantee that the guard is `Send`. If this
/// assertion fires a compile error the push pipeline's
/// `tokio::sync::Mutex<Option<MetaDbGuard>>` field will no longer
/// let the pipeline's `execute` future be `Send`, and
/// `tokio::spawn` from the remote helper will fall over with a
/// confusing higher-ranked lifetime error. Keep this here.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<MetaDbGuard>();
};

fn stub_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

fn fresh_metadb() -> MetaDb {
    MetaDb::new(
        stub_store(),
        String::from("org/my-repo"),
        MetaDbConfig::for_repo("org/my-repo"),
    )
}

#[tokio::test]
async fn guard_close_succeeds_on_fresh_session() {
    let guard = MetaDbGuard::new(fresh_metadb());
    guard
        .close()
        .await
        .expect("close on a guard that opened nothing must succeed");
}

#[tokio::test]
async fn guard_close_with_metrics_does_not_touch_drop_counter() {
    let metrics = Arc::new(Metrics::new());
    let guard = MetaDbGuard::new_with_metrics(fresh_metadb(), Arc::clone(&metrics));

    guard.close().await.expect("happy-path close");

    assert_eq!(
        metrics.snapshot().metadb_close_on_drop_count,
        0,
        "explicit close must not bump the drop counter"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guard_drop_increments_counter_when_not_closed() {
    let metrics = Arc::new(Metrics::new());

    {
        let _guard = MetaDbGuard::new_with_metrics(fresh_metadb(), Arc::clone(&metrics));
        // Intentionally drop without calling `close()`.
    }

    assert_eq!(
        metrics.snapshot().metadb_close_on_drop_count,
        1,
        "drop path must bump metadb_close_on_drop_count exactly once"
    );
}

#[tokio::test]
async fn guard_drop_does_not_deadlock_current_thread_runtime() {
    let guard = MetaDbGuard::new(fresh_metadb());
    let file = guard.file_index().await.expect("open file index");
    assert!(
        file.get_legacy(&crab_xet::hash::MerkleHash::from([9u64, 8, 7, 6]))
            .await
            .expect("lookup")
            .is_none()
    );

    drop(guard);
    tokio::task::yield_now().await;
}

#[tokio::test]
async fn guard_forwards_accessors_to_inner_metadb() {
    let guard = MetaDbGuard::new(fresh_metadb());

    // file_index forwarder lazy-opens the DB and returns a usable
    // store that answers a miss correctly.
    let file = guard.file_index().await.expect("file_index forwarder");
    let missing = crab_xet::hash::MerkleHash::from([1u64, 2, 3, 4]);
    assert!(file.get_legacy(&missing).await.expect("get").is_none());

    // new_transaction forwarder returns a fresh empty txn.
    let txn = guard.new_transaction().expect("transaction");
    assert!(txn.is_empty());

    // commit forwarder swallows the empty transaction.
    let receipt = guard.commit(txn).await.expect("commit empty");
    assert_eq!(receipt.file_ops_written, 0);
    assert_eq!(receipt.chunk_ops_written, 0);

    guard.close().await.expect("close");
}
