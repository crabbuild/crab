use super::*;
use tempfile::TempDir;

fn hash(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed, seed, seed])
}

fn xorb_ref(xorb_seed: u64, idx: u32) -> XorbRef {
    XorbRef {
        xorb_hash: hash(xorb_seed),
        chunk_index: idx,
        uncompressed_size: 0,
    }
}

fn temp_index() -> (TempDir, PersistentChunkIndex) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");
    let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
    (dir, idx)
}

#[test]
fn open_creates_new_db() {
    let (_dir, idx) = temp_index();
    idx.verify_schema().unwrap();
    assert!(idx.installed_shards().unwrap().is_empty());
    assert!(idx.load_all().unwrap().is_empty());
}

#[test]
fn get_missing_returns_none() {
    let (_dir, idx) = temp_index();
    assert!(idx.get(&hash(42)).unwrap().is_none());
}

#[test]
fn get_batch_preserves_order_duplicates_and_misses() {
    let (_dir, idx) = temp_index();
    let entries = vec![
        (hash(1), xorb_ref(100, 0)),
        (hash(2), xorb_ref(100, 1)),
        (hash(3), xorb_ref(101, 0)),
    ];
    idx.install_shard(hash(999), &entries).unwrap();

    let got = idx
        .get_batch(&[hash(2), hash(404), hash(1), hash(2), hash(3)])
        .unwrap();

    assert_eq!(
        got,
        vec![
            Some(xorb_ref(100, 1)),
            None,
            Some(xorb_ref(100, 0)),
            Some(xorb_ref(100, 1)),
            Some(xorb_ref(101, 0)),
        ]
    );
}

#[test]
fn install_shard_and_get() {
    let (_dir, idx) = temp_index();
    let shard = hash(999);
    let entries = vec![
        (hash(1), xorb_ref(100, 0)),
        (hash(2), xorb_ref(100, 1)),
        (hash(3), xorb_ref(101, 0)),
    ];

    idx.install_shard(shard, &entries).unwrap();

    assert_eq!(idx.get(&hash(1)).unwrap(), Some(xorb_ref(100, 0)));
    assert_eq!(idx.get(&hash(2)).unwrap(), Some(xorb_ref(100, 1)));
    assert_eq!(idx.get(&hash(3)).unwrap(), Some(xorb_ref(101, 0)));
    assert!(idx.get(&hash(4)).unwrap().is_none());

    let shards = idx.installed_shards().unwrap();
    assert_eq!(shards.len(), 1);
    assert_eq!(shards[0], shard);
}

#[test]
fn install_shard_is_idempotent_for_same_entries() {
    let (_dir, idx) = temp_index();
    let shard = hash(999);
    let entries = vec![(hash(1), xorb_ref(100, 0))];

    idx.install_shard(shard, &entries).unwrap();
    idx.install_shard(shard, &entries).unwrap();

    assert!(idx.get(&hash(1)).unwrap().is_some());
    assert_eq!(idx.load_all().unwrap().len(), 1);
    assert_eq!(idx.installed_shards().unwrap().len(), 1);
}

#[test]
fn install_shard_repairs_marker_without_entries() {
    let (_dir, idx) = temp_index();
    let shard = hash(999);
    let entries = vec![(hash(1), xorb_ref(100, 0)), (hash(2), xorb_ref(100, 1))];

    idx.install_shard(shard, &[]).unwrap();
    assert!(idx.has_shard(&shard).unwrap());
    assert!(idx.load_all().unwrap().is_empty());

    idx.install_shard(shard, &entries).unwrap();

    assert_eq!(idx.get(&hash(1)).unwrap(), Some(xorb_ref(100, 0)));
    assert_eq!(idx.get(&hash(2)).unwrap(), Some(xorb_ref(100, 1)));
    assert_eq!(idx.installed_shards().unwrap(), vec![shard]);
}

#[test]
fn insert_batch_adds_entries_without_marking_shards_installed() {
    let (_dir, idx) = temp_index();
    let entries = vec![
        (hash(1), xorb_ref(100, 0)),
        (hash(2), xorb_ref(100, 1)),
        (hash(3), xorb_ref(101, 0)),
    ];

    idx.insert_batch(&entries).unwrap();

    assert_eq!(idx.get(&hash(1)).unwrap(), Some(xorb_ref(100, 0)));
    assert_eq!(idx.get(&hash(2)).unwrap(), Some(xorb_ref(100, 1)));
    assert_eq!(idx.get(&hash(3)).unwrap(), Some(xorb_ref(101, 0)));
    assert!(
        idx.installed_shards().unwrap().is_empty(),
        "lazy chunk fills must not claim a full shard is installed"
    );
}

#[test]
fn load_all_returns_all_entries() {
    let (_dir, idx) = temp_index();
    let entries = vec![(hash(1), xorb_ref(100, 0)), (hash(2), xorb_ref(100, 1))];
    idx.install_shard(hash(999), &entries).unwrap();

    let all = idx.load_all().unwrap();
    assert_eq!(all.len(), 2);
    assert!(
        all.iter()
            .any(|(h, r)| *h == hash(1) && *r == xorb_ref(100, 0))
    );
    assert!(
        all.iter()
            .any(|(h, r)| *h == hash(2) && *r == xorb_ref(100, 1))
    );
}

#[test]
fn rebuild_from_cache_replaces_all_data() {
    let (_dir, idx) = temp_index();

    idx.install_shard(hash(1), &[(hash(10), xorb_ref(100, 0))])
        .unwrap();

    let new_shards = vec![
        (
            hash(2),
            vec![(hash(20), xorb_ref(200, 0)), (hash(21), xorb_ref(200, 1))],
        ),
        (hash(3), vec![(hash(30), xorb_ref(300, 0))]),
    ];
    idx.rebuild_from_cache(&new_shards).unwrap();

    assert!(idx.get(&hash(10)).unwrap().is_none());
    assert!(idx.get(&hash(20)).unwrap().is_some());
    assert!(idx.get(&hash(21)).unwrap().is_some());
    assert!(idx.get(&hash(30)).unwrap().is_some());

    let shards = idx.installed_shards().unwrap();
    assert_eq!(shards.len(), 2);
    assert!(shards.contains(&hash(2)));
    assert!(shards.contains(&hash(3)));
    assert!(!shards.contains(&hash(1)));
}

#[test]
fn open_rejects_schema_mismatch_without_mutation() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");

    {
        let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
        idx.insert(&hash(1), &xorb_ref(2, 0)).unwrap();
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE meta_v1 SET value = ?1 WHERE key = ?2",
            params!["0", SCHEMA_VERSION_KEY],
        )
        .unwrap();
    }

    assert!(PersistentChunkIndex::open_or_create(&path).is_err());
    let conn = Connection::open(&path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta_v1 WHERE key = ?1",
            params![SCHEMA_VERSION_KEY],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, "0");
    let entries: i64 = conn
        .query_row("SELECT COUNT(1) FROM chunks_v1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(entries, 1);
}

#[test]
fn open_rejects_non_sqlite_cache_file_without_mutation() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");
    let retired = b"this used to be a different cache engine";
    std::fs::write(&path, retired).unwrap();

    assert!(PersistentChunkIndex::open_or_create(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), retired);
}

#[test]
fn reopen_preserves_data() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");

    {
        let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
        idx.install_shard(hash(1), &[(hash(10), xorb_ref(100, 0))])
            .unwrap();
    }

    let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
    assert_eq!(idx.get(&hash(10)).unwrap(), Some(xorb_ref(100, 0)));
    assert_eq!(idx.installed_shards().unwrap().len(), 1);
}

#[test]
fn inspect_is_read_only_and_counts_without_loading_rows() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");
    let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
    idx.install_shard(
        hash(1),
        &[(hash(10), xorb_ref(100, 0)), (hash(11), xorb_ref(100, 1))],
    )
    .unwrap();
    idx.set_cache_gc_generation(7).unwrap();
    drop(idx);

    let stats = PersistentChunkIndex::inspect(&path).unwrap().unwrap();

    assert_eq!(stats.entry_count, 2);
    assert_eq!(stats.installed_shard_count, 1);
    assert_eq!(stats.cache_gc_generation, 7);
}

#[test]
fn inspect_missing_index_does_not_create_it() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("missing.sqlite");

    assert_eq!(PersistentChunkIndex::inspect(&path).unwrap(), None);
    assert!(!path.exists());
}

#[test]
fn hash_serialization_round_trip() {
    let original = hash(98765);
    let bytes = hash_bytes(&original);
    let deserialized = blob_to_hash(bytes.to_vec()).unwrap();
    assert_eq!(original, deserialized);
}

#[test]
fn has_shard_returns_true_for_installed() {
    let (_dir, idx) = temp_index();
    let shard = hash(999);
    idx.install_shard(shard, &[(hash(1), xorb_ref(100, 0))])
        .unwrap();

    assert!(idx.has_shard(&shard).unwrap());
    assert!(!idx.has_shard(&hash(888)).unwrap());
}

#[test]
fn insert_and_get_round_trip() {
    let (_dir, idx) = temp_index();
    let chunk = hash(7);
    let target = xorb_ref(42, 3);

    idx.insert(&chunk, &target).unwrap();

    assert_eq!(idx.get(&chunk).unwrap(), Some(target));
    assert!(!idx.has_shard(&chunk).unwrap());
    assert!(idx.installed_shards().unwrap().is_empty());
}

#[test]
fn cache_gc_generation_defaults_to_zero() {
    let (_dir, idx) = temp_index();
    assert_eq!(idx.cache_gc_generation().unwrap(), 0);
}

#[test]
fn cache_gc_generation_round_trips() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");

    {
        let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
        idx.set_cache_gc_generation(42).unwrap();
        assert_eq!(idx.cache_gc_generation().unwrap(), 42);
    }

    let idx = PersistentChunkIndex::open_or_create(&path).unwrap();
    assert_eq!(idx.cache_gc_generation().unwrap(), 42);
}

#[test]
fn clear_entries_wipes_chunks_and_shards_but_keeps_generation() {
    let (_dir, idx) = temp_index();

    let shard = hash(900);
    let entries = vec![(hash(1), xorb_ref(100, 0)), (hash(2), xorb_ref(100, 1))];
    idx.install_shard(shard, &entries).unwrap();
    idx.set_cache_gc_generation(7).unwrap();

    idx.clear_entries().unwrap();

    assert!(idx.get(&hash(1)).unwrap().is_none());
    assert!(idx.get(&hash(2)).unwrap().is_none());
    assert!(idx.load_all().unwrap().is_empty());
    assert!(idx.installed_shards().unwrap().is_empty());
    assert!(!idx.has_shard(&shard).unwrap());
    idx.verify_schema().unwrap();
    assert_eq!(idx.cache_gc_generation().unwrap(), 7);
}

#[test]
fn open_or_create_allows_multiple_live_handles() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");

    let first = PersistentChunkIndex::open_or_create(&path).unwrap();
    let shard = hash(999);
    let entries = vec![(hash(1), xorb_ref(100, 0)), (hash(2), xorb_ref(100, 1))];
    first.install_shard(shard, &entries).unwrap();

    let second = PersistentChunkIndex::open_or_create(&path).unwrap();
    assert_eq!(second.load_all().unwrap().len(), 2);
    assert!(second.has_shard(&shard).unwrap());

    second.insert(&hash(3), &xorb_ref(101, 0)).unwrap();
    assert_eq!(first.get(&hash(3)).unwrap(), Some(xorb_ref(101, 0)));
}

#[test]
fn open_shared_reuses_live_handle_for_same_path() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");

    let first = PersistentChunkIndex::open_shared(&path).unwrap();
    first
        .install_shard(hash(999), &[(hash(1), xorb_ref(100, 0))])
        .unwrap();

    let second = PersistentChunkIndex::open_shared(&path).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(second.get(&hash(1)).unwrap(), Some(xorb_ref(100, 0)));

    drop(first);
    drop(second);

    let reopened = PersistentChunkIndex::open_or_create(&path).unwrap();
    assert_eq!(reopened.get(&hash(1)).unwrap(), Some(xorb_ref(100, 0)));
}

#[cfg(unix)]
#[test]
fn cold_index_creates_private_database_and_sqlite_side_files() {
    use std::os::unix::fs::PermissionsExt as _;

    for shared in [false, true] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("chunk-index.sqlite");
        let index = if shared {
            PersistentChunkIndex::open_shared(&path).unwrap()
        } else {
            Arc::new(PersistentChunkIndex::open_or_create(&path).unwrap())
        };
        index
            .install_shard(hash(1), &[(hash(2), xorb_ref(3, 0))])
            .unwrap();
        let modes: Vec<_> = [
            "chunk-index.sqlite",
            "chunk-index.sqlite-wal",
            "chunk-index.sqlite-shm",
        ]
        .into_iter()
        .map(|name| {
            std::fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        })
        .collect();
        assert_eq!(modes, [0o600; 3], "shared={shared}");
    }
}

#[cfg(unix)]
#[test]
fn cold_index_open_creates_private_ancestors_without_changing_existing_parent() {
    use std::os::unix::fs::PermissionsExt as _;

    for shared in [false, true] {
        let dir = TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let root = dir.path().join("cache");
        let parent = root.join("buckets").join("bucket");
        let path = parent.join("chunk-index.sqlite");
        if shared {
            drop(PersistentChunkIndex::open_shared(&path).unwrap());
        } else {
            drop(PersistentChunkIndex::open_or_create(&path).unwrap());
        }
        let modes: Vec<_> = [dir.path(), &root, &root.join("buckets"), &parent]
            .into_iter()
            .map(|path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777)
            .collect();
        assert_eq!(modes, [0o755, 0o700, 0o700, 0o700], "shared={shared}");
    }
}

#[test]
fn concurrent_install_shard_stress() {
    use std::sync::Arc;
    use std::thread;

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chunk-index.sqlite");
    let idx = Arc::new(PersistentChunkIndex::open_or_create(&path).unwrap());

    const NUM_SHARDS: u64 = 50;
    const ENTRIES_PER_SHARD: u64 = 20;

    let mut handles = Vec::new();
    for i in 0..NUM_SHARDS {
        let idx = Arc::clone(&idx);
        handles.push(thread::spawn(move || {
            let shard = hash(1000 + i);
            let entries: Vec<_> = (0..ENTRIES_PER_SHARD)
                .map(|j| {
                    let chunk = hash(i * 10_000 + j);
                    let xr = xorb_ref(2000 + i, j as u32);
                    (chunk, xr)
                })
                .collect();
            idx.install_shard(shard, &entries).unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let installed = idx.installed_shards().unwrap();
    assert_eq!(installed.len(), NUM_SHARDS as usize);
    let all_entries = idx.load_all().unwrap();
    assert_eq!(all_entries.len(), (NUM_SHARDS * ENTRIES_PER_SHARD) as usize);

    drop(idx);
    let reopened = PersistentChunkIndex::open_or_create(&path).unwrap();
    assert_eq!(
        reopened.installed_shards().unwrap().len(),
        NUM_SHARDS as usize
    );
    assert_eq!(
        reopened.load_all().unwrap().len(),
        (NUM_SHARDS * ENTRIES_PER_SHARD) as usize
    );
}

#[test]
fn install_shard_idempotency_under_repeat() {
    let (_dir, idx) = temp_index();
    let shard = hash(42);
    let entries = vec![(hash(1), xorb_ref(100, 0)), (hash(2), xorb_ref(100, 1))];

    for _ in 0..10 {
        idx.install_shard(shard, &entries).unwrap();
    }

    assert_eq!(idx.load_all().unwrap().len(), 2);
    assert_eq!(idx.installed_shards().unwrap().len(), 1);
}
