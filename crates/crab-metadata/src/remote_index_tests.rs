use super::*;
use futures_util::StreamExt;
use object_store::memory::InMemory;

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed.wrapping_mul(31), seed.wrapping_mul(97), seed])
}

#[tokio::test]
async fn unopened_index_rejects_entries_before_writing_either_index() {
    let hash = hash_from_seed(1);
    let files = [(
        hash,
        CommittedFileRecord {
            recipe_hash: [1; 32],
            shard_hash: hash,
            committed_generation: 1,
            shard_index_hash: hash,
        },
    )];
    let chunks = [(
        hash,
        CommittedChunkReceipt {
            schema_version: crate::receipts::RECEIPT_SCHEMA_VERSION,
            chunk_hash: hash.into(),
            xorb_hash: hash.into(),
            chunk_index: 0,
            uncompressed_size: 100,
            origin: OriginReceipt::new(
                "origin".into(),
                "xorbs/object".into(),
                hash.into(),
                [9; 32],
                100,
                None,
                None,
            ),
            source_repo_prefix: "org/repo".into(),
            source_shard_hash: hash.into(),
            committed_generation: 1,
            shard_index_hash: hash.into(),
            gc_registry_generation: 1,
        },
    )];
    for (write_files, write_chunks, missing) in [
        (false, true, FILE_INDEX_DB_LABEL),
        (true, false, CHUNK_INDEX_DB_LABEL),
    ] {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let config = RemoteIndexConfig::for_repo("org/repo");
        let writer = RemoteIndexWriter::open(store, &config, write_files, write_chunks)
            .await
            .unwrap();
        let result = writer.write_entries(&files, &chunks).await;
        let file_value = match &writer.file_db {
            Some(db) => db.get(encode_committed_file_key(&hash, 1)).await.unwrap(),
            None => None,
        };
        let chunk_value = match &writer.chunk_db {
            Some(db) => db
                .get(encode_committed_chunk_head_key(&hash))
                .await
                .unwrap(),
            None => None,
        };
        writer.close().await.unwrap();
        assert!(
            matches!(result, Err(MetadataError::Internal(message)) if message.contains(missing))
        );
        assert!(
            file_value.is_none() && chunk_value.is_none(),
            "rejected batch must not write either index"
        );
    }
}

#[tokio::test]
async fn bounded_writer_defers_remote_flush_until_close() {
    let memory = Arc::new(InMemory::new());
    let store: Arc<dyn ObjectStore> = memory.clone();
    let config = RemoteIndexConfig::for_repo("org/buffered");
    let writer = RemoteIndexWriter::open(store, &config, true, false)
        .await
        .expect("open writer");
    let objects_after_open = memory.list(None).count().await;

    for seed in 1..=8 {
        writer
            .write_entries(
                &[(
                    hash_from_seed(seed),
                    CommittedFileRecord {
                        recipe_hash: [seed as u8; 32],
                        shard_hash: hash_from_seed(seed + 100),
                        committed_generation: 1,
                        shard_index_hash: hash_from_seed(500),
                    },
                )],
                &[],
            )
            .await
            .expect("buffer entry");
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    assert_eq!(memory.list(None).count().await, objects_after_open);
    writer.close().await.expect("close writer");
    assert!(memory.list(None).count().await > objects_after_open);
}

fn committed_receipt(
    chunk_hash: MerkleHash,
    xorb_ref: XorbRef,
    generation: u64,
) -> CommittedChunkReceipt {
    CommittedChunkReceipt {
        schema_version: crate::receipts::RECEIPT_SCHEMA_VERSION,
        chunk_hash: chunk_hash.into(),
        xorb_hash: xorb_ref.xorb_hash.into(),
        chunk_index: xorb_ref.chunk_index,
        uncompressed_size: xorb_ref.uncompressed_size,
        origin: crate::receipts::OriginReceipt::new(
            "canonical-origin".to_owned(),
            crab_storage::canonical_global_content_path("xorbs", &xorb_ref.xorb_hash.hex())
                .to_string(),
            xorb_ref.xorb_hash.into(),
            [9; 32],
            32,
            None,
            None,
        ),
        source_repo_prefix: "org/repo".to_owned(),
        source_shard_hash: hash_from_seed(3).into(),
        committed_generation: generation,
        shard_index_hash: hash_from_seed(4).into(),
        gc_registry_generation: 1,
    }
}

#[tokio::test]
async fn headless_scan_matches_batch_head_selection() {
    let chunk_hash = hash_from_seed(1);
    for generations in [[1, 1], [1, 2]] {
        for reverse in [false, true] {
            let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
            let config = RemoteIndexConfig::for_repo("org/repo");
            let mut entries = generations.map(|generation| {
                (
                    chunk_hash,
                    committed_receipt(
                        chunk_hash,
                        XorbRef {
                            xorb_hash: hash_from_seed(2),
                            chunk_index: 0,
                            uncompressed_size: 4096,
                        },
                        generation,
                    ),
                )
            });
            entries[1].1.chunk_index = 1;
            if reverse {
                entries.reverse();
            }
            write_index_entries(Arc::clone(&store), &config, &[], &entries)
                .await
                .expect("write competing placements");
            let with_head = read_chunk_index_entry(Arc::clone(&store), &config, &chunk_hash)
                .await
                .expect("read head")
                .expect("head placement");

            let db = open_writer(
                Arc::clone(&store),
                &config.chunk_index_path,
                CHUNK_INDEX_DB_LABEL,
            )
            .await
            .expect("open head deletion writer");
            db.delete(encode_committed_chunk_head_key(&chunk_hash))
                .await
                .expect("buffer head deletion");
            db.close().await.expect("persist head deletion");
            let without_head = read_chunk_index_entry(store, &config, &chunk_hash)
                .await
                .expect("scan immutable placements");
            assert_eq!(
                without_head,
                Some(with_head),
                "generations={generations:?}, reverse={reverse}"
            );
        }
    }
}

#[tokio::test]
async fn write_index_entries_reads_committed_entry() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let config = RemoteIndexConfig::for_repo_with_global_prefix("org/repo", ".crab");
    let chunk_hash = hash_from_seed(1);
    let xorb_ref = XorbRef {
        xorb_hash: hash_from_seed(2),
        chunk_index: 7,
        uncompressed_size: 4096,
    };

    let receipt = committed_receipt(chunk_hash, xorb_ref, 1);
    write_index_entries(Arc::clone(&store), &config, &[], &[(chunk_hash, receipt)])
        .await
        .expect("write committed entry");

    let got = read_chunk_index_entry(store, &config, &chunk_hash)
        .await
        .expect("read chunk index")
        .expect("committed chunk entry");
    assert_eq!(got, xorb_ref);
}

#[tokio::test]
async fn read_chunk_index_entry_returns_none_for_fresh_database() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let config = RemoteIndexConfig::for_repo("org/repo");

    let got = read_chunk_index_entry(store, &config, &hash_from_seed(1))
        .await
        .expect("read fresh index");
    assert!(got.is_none());
}

#[test]
fn config_paths_trim_prefix_slashes() {
    let config = RemoteIndexConfig::for_repo_with_global_prefix("org/repo/", ".crab/");

    assert_eq!(config.file_index_path, "org/repo/file_index_db/");
    assert_eq!(config.chunk_index_path, ".crab/chunk_index_db/");
}
