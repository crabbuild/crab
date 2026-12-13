use std::sync::Arc;

use object_store::ObjectStore;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;

use super::*;
use crate::core::error::{CrabError, MetaDbError};

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([
        seed,
        seed.wrapping_mul(31),
        seed.wrapping_mul(97),
        seed.wrapping_mul(127),
    ])
}

async fn open_store() -> Arc<Db> {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let db = Db::open(store, ObjectPath::from("file_index_db"), DB_LABEL)
        .await
        .expect("open db");
    Arc::new(db)
}

/// Seed a file-index entry by committing a small transaction
/// through the public store surface, then constructing a fresh
/// store over the same handle to read back.
async fn seed_via_store(
    store: &FileIndexStore,
    db: &Arc<Db>,
    file_hash: &MerkleHash,
    shard_hash: &MerkleHash,
) {
    let mut txn = Transaction::new();
    store.save_legacy(&mut txn, file_hash, shard_hash);
    let (fi_batch, _ci_batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    db.write(fi_batch).await.expect("write seeded entry");
}

#[tokio::test]
async fn file_index_get_returns_none_for_missing_key() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));
    let got = store
        .get_legacy(&hash_from_seed(1))
        .await
        .expect("get empty");
    assert!(got.is_none());
    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_get_round_trips_a_written_pair() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));

    let file = hash_from_seed(42);
    let shard = hash_from_seed(4242);
    seed_via_store(&store, &db, &file, &shard).await;

    let got = store
        .get_legacy(&file)
        .await
        .expect("get succeeds")
        .expect("key present");
    assert_eq!(got, shard);

    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_get_batch_preserves_order() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));

    // Seed 5 pairs.
    let seeded: Vec<(MerkleHash, MerkleHash)> = (0u64..5)
        .map(|i| (hash_from_seed(100 + i), hash_from_seed(900 + i)))
        .collect();
    for (f, s) in &seeded {
        seed_via_store(&store, &db, f, s).await;
    }

    // Interleave hits and misses to make sure `result[i]` is
    // aligned with input index, not keyspace order.
    let misses: Vec<MerkleHash> = (0u64..3).map(|i| hash_from_seed(9000 + i)).collect();
    let query: Vec<MerkleHash> = vec![
        seeded[3].0,
        misses[0],
        seeded[0].0,
        seeded[4].0,
        misses[1],
        seeded[1].0,
        misses[2],
        seeded[2].0,
    ];
    let results = store.get_legacy_batch(&query).await.expect("batch");
    let expected: Vec<Option<MerkleHash>> = vec![
        Some(seeded[3].1),
        None,
        Some(seeded[0].1),
        Some(seeded[4].1),
        None,
        Some(seeded[1].1),
        None,
        Some(seeded[2].1),
    ];
    assert_eq!(results, expected);

    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_get_batch_empty_is_empty() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));
    let got = store.get_legacy_batch(&[]).await.expect("empty batch");
    assert!(got.is_empty());
    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_save_batch_records_every_entry() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));

    let entries: Vec<(MerkleHash, MerkleHash)> = (0u64..3)
        .map(|i| (hash_from_seed(i), hash_from_seed(100 + i)))
        .collect();

    let mut txn = Transaction::new();
    store.save_legacy_batch(&mut txn, &entries);
    let (fi_batch, _ci_batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    db.write(fi_batch).await.expect("write");

    for (f, s) in &entries {
        assert_eq!(
            store.get_legacy(f).await.expect("get").expect("present"),
            *s,
            "entry for {f:?} must round-trip"
        );
    }

    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_delete_removes_entry() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));

    let f = hash_from_seed(5);
    let s = hash_from_seed(50);
    seed_via_store(&store, &db, &f, &s).await;
    assert!(store.get_legacy(&f).await.expect("get").is_some());

    let mut txn = Transaction::new();
    store.delete_legacy(&mut txn, &f);
    let (fi_batch, _ci_batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    db.write(fi_batch).await.expect("write delete");

    assert!(
        store
            .get_legacy(&f)
            .await
            .expect("get after delete")
            .is_none(),
        "delete must remove the entry"
    );

    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_gc_prefix_tombstones_only_unreferenced_committed_rows() {
    let db = open_store().await;
    let store = FileIndexStore::new(Arc::clone(&db));
    let retained = hash_from_seed(10);
    let stale = hash_from_seed(20);
    let entries = [
        (
            retained,
            CommittedFileRecord {
                recipe_hash: [1; 32],
                shard_hash: hash_from_seed(100),
                committed_generation: 1,
                shard_index_hash: hash_from_seed(200),
            },
        ),
        (
            stale,
            CommittedFileRecord {
                recipe_hash: [2; 32],
                shard_hash: hash_from_seed(101),
                committed_generation: 1,
                shard_index_hash: hash_from_seed(201),
            },
        ),
        (
            stale,
            CommittedFileRecord {
                recipe_hash: [3; 32],
                shard_hash: hash_from_seed(102),
                committed_generation: 2,
                shard_index_hash: hash_from_seed(202),
            },
        ),
    ];
    let mut txn = Transaction::new();
    store.save_committed_batch(&mut txn, &entries);
    let (batch, _) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    db.write(batch).await.expect("seed committed rows");

    let removed = store
        .gc_unreferenced_committed_prefix(&[PREFIX_COMMITTED], &HashSet::from([retained]), false, 1)
        .await
        .expect("sweep stale rows");

    assert_eq!(removed, 2);
    assert!(store.get_committed_batch(&[retained]).await.unwrap()[0].is_some());
    assert!(store.get_committed_batch(&[stale]).await.unwrap()[0].is_none());
    db.close().await.expect("close");
}

#[tokio::test]
async fn file_index_get_reports_corrupt_value_on_wrong_length() {
    let db = open_store().await;

    // Seed a malformed value through a raw WriteBatch so the
    // store's read path hits the length check.
    let f = hash_from_seed(7);
    let mut batch = slatedb::WriteBatch::new();
    batch.put(
        encode_content_key(&f).as_slice(),
        b"not-32-bytes".as_slice(),
    );
    db.write(batch).await.expect("seed corrupt value");

    let store = FileIndexStore::new(Arc::clone(&db));
    let err = store
        .get_legacy(&f)
        .await
        .expect_err("corrupt value must fail");
    match err {
        CrabError::MetaDb(MetaDbError::CorruptValue {
            db: label, reason, ..
        }) => {
            assert_eq!(label, DB_LABEL);
            assert!(
                reason.contains("32-byte"),
                "reason should name the invariant: {reason}"
            );
        }
        other => panic!("unexpected error variant: {other:?}"),
    }

    db.close().await.expect("close");
}
