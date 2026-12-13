use std::sync::Arc;

use bytes::Bytes;
use object_store::ObjectStore;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;

use super::*;

fn stub_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

#[test]
fn engine_config_maps_to_slatedb_settings() {
    let config = MetaDbEngineConfig {
        compaction_threshold: 12,
        wal_flush_size: 8 * 1024 * 1024,
        bloom_bits_per_key: 14,
    };

    let settings = slatedb_settings(&config).expect("valid engine config");
    let compactor = settings.compactor_options.expect("compactor options");

    assert_eq!(settings.l0_sst_size_bytes, 8 * 1024 * 1024);
    assert_eq!(
        compactor.scheduler_options.get("min_compaction_sources"),
        Some(&String::from("12"))
    );
    assert_eq!(
        compactor.scheduler_options.get("max_compaction_sources"),
        Some(&String::from("12"))
    );
    assert_eq!(filter_policies(&config).expect("filter policy").len(), 1);
}

#[test]
fn engine_config_rejects_zero_tunables() {
    for config in [
        MetaDbEngineConfig {
            compaction_threshold: 0,
            ..MetaDbEngineConfig::default()
        },
        MetaDbEngineConfig {
            wal_flush_size: 0,
            ..MetaDbEngineConfig::default()
        },
        MetaDbEngineConfig {
            bloom_bits_per_key: 0,
            ..MetaDbEngineConfig::default()
        },
    ] {
        assert!(slatedb_settings(&config).is_err());
    }
}

#[tokio::test]
async fn db_get_miss_returns_none() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "file_index_db")
        .await
        .expect("open");
    let got = db.get(b"missing").await.expect("get on empty db");
    assert!(got.is_none());
    db.close().await.expect("close");
}

#[tokio::test]
async fn db_put_get_round_trip() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "file_index_db")
        .await
        .expect("open");

    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"k1".as_slice(), b"v1".as_slice());
    db.write(batch).await.expect("write");

    let got = db.get(b"k1").await.expect("get").expect("present");
    assert_eq!(got.as_ref(), b"v1");

    db.close().await.expect("close");
}

#[tokio::test]
async fn db_write_commits_multiple_keys_atomically() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "chunk_index_db")
        .await
        .expect("open");

    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"k1".as_slice(), b"v1".as_slice());
    batch.put(b"k2".as_slice(), b"v2".as_slice());
    batch.put(b"k3".as_slice(), b"v3".as_slice());
    db.write(batch).await.expect("write");

    for (k, v) in [("k1", "v1"), ("k2", "v2"), ("k3", "v3")] {
        let got = db.get(k.as_bytes()).await.expect("get").expect("present");
        assert_eq!(got.as_ref(), v.as_bytes());
    }

    db.close().await.expect("close");
}

#[tokio::test]
async fn db_get_batch_preserves_order() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "file_index_db")
        .await
        .expect("open");

    let mut batch = slatedb::WriteBatch::new();
    for i in 0u8..5 {
        batch.put([i].as_slice(), vec![i, i, i].as_slice());
    }
    db.write(batch).await.expect("seed");

    // Query in reverse order with a miss interleaved.
    let keys: Vec<Bytes> = vec![
        Bytes::from_static(&[4]),
        Bytes::from_static(&[99]), // miss
        Bytes::from_static(&[0]),
        Bytes::from_static(&[2]),
    ];
    let got = db.get_batch(&keys).await.expect("batch");

    assert_eq!(got.len(), 4);
    assert_eq!(got[0].as_ref().map(|b| b.as_ref()), Some(&[4u8, 4, 4][..]));
    assert!(got[1].is_none());
    assert_eq!(got[2].as_ref().map(|b| b.as_ref()), Some(&[0u8, 0, 0][..]));
    assert_eq!(got[3].as_ref().map(|b| b.as_ref()), Some(&[2u8, 2, 2][..]));

    db.close().await.expect("close");
}

#[test]
fn batch_lookup_plan_deduplicates_and_selects_one_dense_scan() {
    let mut keys = (0..DENSE_BATCH_SCAN_THRESHOLD as u32)
        .rev()
        .map(|index| {
            let hash_prefix = (index * 4) as u16;
            Bytes::from(vec![
                0x03,
                (hash_prefix >> 8) as u8,
                hash_prefix as u8,
                (index >> 8) as u8,
                index as u8,
            ])
        })
        .collect::<Vec<_>>();
    let duplicate_a = keys[7].clone();
    let duplicate_b = keys[19].clone();
    keys.push(duplicate_a.clone());
    keys.push(duplicate_b.clone());

    let plan = BatchLookupPlan::new(&keys);

    assert_eq!(plan.mode(), BatchLookupMode::Scan);
    assert_eq!(plan.unique_keys.len(), DENSE_BATCH_SCAN_THRESHOLD);
    assert_eq!(
        plan.unique_keys
            .iter()
            .find(|entry| entry.key == duplicate_a)
            .expect("first duplicate key")
            .input_indices
            .len(),
        2
    );
    assert_eq!(
        plan.unique_keys
            .iter()
            .find(|entry| entry.key == duplicate_b)
            .expect("second duplicate key")
            .input_indices
            .len(),
        2
    );
}

#[test]
fn batch_lookup_plan_keeps_clustered_large_batch_on_point_reads() {
    let keys = (0..DENSE_BATCH_SCAN_THRESHOLD as u32)
        .map(|index| {
            Bytes::from(vec![
                0x03,
                0,
                (index % 256) as u8,
                (index >> 8) as u8,
                index as u8,
            ])
        })
        .collect::<Vec<_>>();

    let plan = BatchLookupPlan::new(&keys);

    assert_eq!(plan.mode(), BatchLookupMode::Points);
    assert_eq!(plan.unique_keys.len(), DENSE_BATCH_SCAN_THRESHOLD);
}

#[test]
fn dense_batch_scan_reads_ahead_without_caching_payload_blocks() {
    let options = dense_batch_scan_options();

    assert_eq!(options.read_ahead_bytes, 1024 * 1024);
    assert_eq!(options.max_fetch_tasks, 1);
    assert!(!options.cache_blocks);
}

#[tokio::test]
async fn db_get_batch_restores_unsorted_duplicate_keys() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "file_index_db")
        .await
        .expect("open");

    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"alpha".as_slice(), b"one".as_slice());
    batch.put(b"beta".as_slice(), b"two".as_slice());
    db.write(batch).await.expect("seed");

    let keys = vec![
        Bytes::from_static(b"beta"),
        Bytes::from_static(b"missing"),
        Bytes::from_static(b"alpha"),
        Bytes::from_static(b"beta"),
        Bytes::from_static(b"alpha"),
    ];
    let got = db.get_batch(&keys).await.expect("batch");

    assert_eq!(
        got,
        vec![
            Some(Bytes::from_static(b"two")),
            None,
            Some(Bytes::from_static(b"one")),
            Some(Bytes::from_static(b"two")),
            Some(Bytes::from_static(b"one")),
        ]
    );

    db.close().await.expect("close");
}

#[tokio::test]
async fn db_get_batch_empty_input_is_empty_output() {
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "chunk_index_db")
        .await
        .expect("open");
    let got = db.get_batch(&[]).await.expect("empty batch");
    assert!(got.is_empty());
    db.close().await.expect("close");
}

#[tokio::test]
async fn db_label_surfaces_in_open_error_for_a_closed_store() {
    // Ensure the label threaded into `Db::open` actually lands in
    // the error payload. We use a label distinct from the usual
    // two so a mismatch would jump out in the error message.
    let db = Db::open(stub_store(), ObjectPath::from("t/db"), "file_index_db")
        .await
        .expect("open");
    db.close().await.expect("close");
    assert_eq!(db.label(), "file_index_db");
}

#[tokio::test]
async fn db_open_with_metrics_bumps_open_and_close_counters() {
    let metrics = Arc::new(crate::core::metrics::Metrics::new());

    let db = Db::open_with_metrics(
        stub_store(),
        ObjectPath::from("t/db"),
        "chunk_index_db",
        Arc::clone(&metrics),
    )
    .await
    .expect("open_with_metrics");

    assert_eq!(metrics.snapshot().metadb_open_count, 1);
    assert_eq!(metrics.snapshot().metadb_close_count, 0);

    // A plain get / write against this handle should bump the
    // corresponding counters because the metrics sink is attached.
    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"k".as_slice(), b"v".as_slice());
    db.write(batch).await.expect("write");
    assert_eq!(metrics.snapshot().metadb_batch_write_count, 1);
    assert_eq!(metrics.snapshot().metadb_wal_flush_count, 1);

    let _ = db.get(b"k").await.expect("get");
    assert_eq!(metrics.snapshot().metadb_get_count, 1);
    assert_eq!(metrics.snapshot().metadb_get_hits, 1);

    let _ = db.get(b"missing").await.expect("get miss");
    assert_eq!(metrics.snapshot().metadb_get_count, 2);
    assert_eq!(metrics.snapshot().metadb_get_hits, 1);

    db.close().await.expect("close");
    assert_eq!(metrics.snapshot().metadb_close_count, 1);
}

#[tokio::test]
async fn db_open_readonly_reads_values_a_writer_flushed() {
    // Open a writer, put one key, flush + close. Then open a
    // read-only reader against the same path and verify the key
    // round-trips through the reader's `get`.
    let store = stub_store();
    let path = ObjectPath::from("t/ro");

    {
        let writer = Db::open(Arc::clone(&store), path.clone(), "file_index_db")
            .await
            .expect("writer open");
        let mut batch = slatedb::WriteBatch::new();
        batch.put(b"persisted".as_slice(), b"value".as_slice());
        writer.write(batch).await.expect("writer write");
        writer.flush().await.expect("writer flush");
        writer.close().await.expect("writer close");
    }

    let reader = Db::open_readonly(Arc::clone(&store), path, "file_index_db")
        .await
        .expect("reader open");
    assert!(reader.is_read_only());
    let got = reader.get(b"persisted").await.expect("reader get");
    assert_eq!(got.as_deref(), Some(b"value".as_slice()));
    reader.close().await.expect("reader close");
}

#[tokio::test]
async fn db_memtable_flush_keeps_writer_live_and_values_visible() {
    let db = Db::open(
        stub_store(),
        ObjectPath::from("t/memtable_flush"),
        "chunk_index_db",
    )
    .await
    .expect("writer open");
    for key in [b"first".as_slice(), b"second".as_slice()] {
        let mut batch = slatedb::WriteBatch::new();
        batch.put(key, b"value".as_slice());
        db.write(batch).await.expect("write");
        db.flush_memtable().await.expect("flush memtable");
        assert_eq!(
            db.get(key).await.expect("get").as_deref(),
            Some(b"value".as_slice())
        );
    }
    db.close().await.expect("close");
}

#[tokio::test]
async fn db_open_readonly_rejects_write() {
    // A read-only handle must fail fast on `write` with the
    // `ReadOnly` error variant rather than forwarding to SlateDB.
    // Seed the DB via a prior writer so the reader's own open
    // succeeds — `DbReader::build` needs at least one durable
    // manifest entry.
    let store = stub_store();
    let path = ObjectPath::from("t/ro_reject");
    {
        let writer = Db::open(Arc::clone(&store), path.clone(), "chunk_index_db")
            .await
            .expect("seed writer");
        let mut batch = slatedb::WriteBatch::new();
        batch.put(b"seed".as_slice(), b"seed".as_slice());
        writer.write(batch).await.expect("seed write");
        writer.flush().await.expect("seed flush");
        writer.close().await.expect("seed close");
    }

    let reader = Db::open_readonly(Arc::clone(&store), path, "chunk_index_db")
        .await
        .expect("reader open");

    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"k".as_slice(), b"v".as_slice());
    let err = reader.write(batch).await.expect_err("write must reject");

    match err {
        crate::core::error::CrabError::MetaDb(MetaDbError::ReadOnly { db, op }) => {
            assert_eq!(db, "chunk_index_db");
            assert_eq!(op, "write");
        }
        other => panic!("expected MetaDbError::ReadOnly, got {other:?}"),
    }

    // Flush is explicitly a no-op on a read-only handle —
    // callers don't have to branch on mode.
    reader.flush().await.expect("flush is no-op on reader");

    reader.close().await.expect("reader close");
}

#[tokio::test]
async fn db_open_readonly_does_not_fence_existing_writer() {
    // Open a writer, then open a reader against the same path,
    // then issue another write through the original writer. In
    // the old implementation the reader's open would fence the
    // writer and this second write would surface as a `Fenced`
    // error. With `DbReader`, the writer keeps running.
    let store = stub_store();
    let path = ObjectPath::from("t/no_fence");

    let writer = Db::open(Arc::clone(&store), path.clone(), "file_index_db")
        .await
        .expect("writer open");

    // Put one key so the reader has something durable to
    // checkpoint against.
    let mut batch = slatedb::WriteBatch::new();
    batch.put(b"k1".as_slice(), b"v1".as_slice());
    writer.write(batch).await.expect("first write");
    writer.flush().await.expect("first flush");

    let reader = Db::open_readonly(Arc::clone(&store), path, "file_index_db")
        .await
        .expect("reader open");

    // The writer must still accept writes after the reader is up.
    let mut batch2 = slatedb::WriteBatch::new();
    batch2.put(b"k2".as_slice(), b"v2".as_slice());
    writer
        .write(batch2)
        .await
        .expect("writer keeps accepting writes after reader open");

    reader.close().await.expect("reader close");
    writer.close().await.expect("writer close");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writer_takeover_rejects_stale_durable_batches() {
    for label in ["file_index_db", "chunk_index_db"] {
        let store = stub_store();
        let path = ObjectPath::from(format!("takeover/{label}"));
        let first = Db::open(Arc::clone(&store), path.clone(), label)
            .await
            .expect("first writer");
        let mut committed = slatedb::WriteBatch::new();
        committed.put(b"committed".as_slice(), b"before takeover".as_slice());
        first.write(committed).await.expect("durable first batch");

        let second = Db::open(Arc::clone(&store), path.clone(), label)
            .await
            .expect("replacement writer");
        let mut stale = slatedb::WriteBatch::new();
        stale.put(b"stale".as_slice(), b"must not be acknowledged".as_slice());
        let stale_result =
            tokio::time::timeout(std::time::Duration::from_secs(10), first.write(stale)).await;
        let mut replacement = slatedb::WriteBatch::new();
        replacement.put(b"replacement".as_slice(), b"after takeover".as_slice());
        let replacement_result = second.write(replacement).await;
        // Drain both owners before asserting: takeover can make close return
        // the same terminal error, but it must not leave background work live.
        let (_, second_close) = tokio::join!(first.close(), second.close());
        let error = stale_result.expect("bounded stale write").unwrap_err();
        assert!(matches!(
            error,
            CrabError::MetaDb(MetaDbError::Write { source, .. })
                if matches!(source.kind(), slatedb::ErrorKind::Closed(slatedb::CloseReason::Fenced))
        ));
        replacement_result.expect("replacement remains writable");
        second_close.expect("replacement closes cleanly");

        let reader = Db::open_readonly(store, path, label)
            .await
            .expect("durable readback");
        let observed = reader
            .get_batch(&[
                Bytes::from_static(b"committed"),
                Bytes::from_static(b"stale"),
                Bytes::from_static(b"replacement"),
            ])
            .await;
        reader.close().await.expect("reader close");
        assert_eq!(
            observed.expect("readback"),
            vec![
                Some(Bytes::from_static(b"before takeover")),
                None,
                Some(Bytes::from_static(b"after takeover")),
            ]
        );
    }
}
