use super::*;

fn make_hash(data: &[u8]) -> MerkleHash {
    let b3 = blake3::hash(data);
    MerkleHash::from_slice(b3.as_bytes()).unwrap()
}

fn temp_cache(max_bytes: u64) -> (tempfile::TempDir, ChunkCache) {
    let dir = tempfile::tempdir().unwrap();
    let cache = ChunkCache::open(dir.path().join("cache/chunks"), Some(max_bytes)).unwrap();
    (dir, cache)
}

#[tokio::test(flavor = "multi_thread")]
async fn put_and_get_round_trip() {
    let (_dir, cache) = temp_cache(1024 * 1024);
    let data = b"hello chunk cache";
    let hash = make_hash(data);

    cache.put(hash, Bytes::from_static(data));
    assert_eq!(cache.get(&hash).as_deref(), Some(&data[..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn get_returns_none_on_miss() {
    let (_dir, cache) = temp_cache(1024 * 1024);
    let hash = make_hash(b"nonexistent");
    assert!(cache.get(&hash).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn contains_reflects_state() {
    let (_dir, cache) = temp_cache(1024 * 1024);
    let data = b"check me";
    let hash = make_hash(data);

    assert!(!cache.contains(&hash));
    cache.put(hash, Bytes::from_static(data));
    assert!(cache.contains(&hash));
}

#[tokio::test(flavor = "multi_thread")]
async fn put_is_idempotent() {
    let (_dir, cache) = temp_cache(1024 * 1024);
    let data = b"idempotent";
    let hash = make_hash(data);

    cache.put(hash, Bytes::from_static(data));
    cache.put(hash, Bytes::from_static(data));

    // No panic, and the entry is still retrievable.
    assert_eq!(cache.get(&hash).as_deref(), Some(&data[..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn persistence_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache/chunks");

    let data = b"persistent chunk";
    let hash = make_hash(data);

    {
        let cache = ChunkCache::open(cache_dir.clone(), Some(1024 * 1024)).unwrap();
        cache.put(hash, Bytes::from_static(data));
        assert_eq!(cache.get(&hash).as_deref(), Some(&data[..]));
    }

    // Reopening after the final handle drops must reuse persisted bytes,
    // not depend on a live process-local handle.
    {
        let cache = ChunkCache::open(cache_dir, Some(1024 * 1024)).unwrap();
        assert_eq!(cache.get(&hash).as_deref(), Some(&data[..]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_singleton_for_same_directory() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache/chunks");

    let first = ChunkCache::open(cache_dir.clone(), Some(1024 * 1024)).unwrap();
    let second = ChunkCache::open(cache_dir, Some(1024 * 1024)).unwrap();

    assert!(Arc::ptr_eq(&first.xet_handle(), &second.xet_handle()));
}

#[tokio::test(flavor = "multi_thread")]
async fn conflicting_live_budget_bypasses_only_the_second_vfs_cache() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache/chunks");
    let first = ChunkCache::open(cache_dir.clone(), Some(1024 * 1024)).unwrap();
    let second = ChunkCache::open(cache_dir, Some(512 * 1024)).unwrap();
    let data = b"first cache remains available";
    let hash = make_hash(data);

    first.put(hash, Bytes::from_static(data));

    assert_eq!(first.get(&hash).as_deref(), Some(&data[..]));
    assert!(second.get(&hash).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn valid_record_checksum_does_not_authorize_wrong_chunk_bytes() {
    let (_dir, cache) = temp_cache(1024 * 1024);
    let hash = make_hash(b"expected");
    cache
        .xet_handle()
        .put(&make_key(&hash), &ChunkRange::new(0, 1), &[0, 5], b"wrong")
        .await
        .unwrap();

    assert!(cache.get(&hash).is_none());
    cache.put(hash, Bytes::from_static(b"expected"));
    assert_eq!(cache.get(&hash).unwrap().as_ref(), b"expected");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn unavailable_storage_is_non_storing_and_preserves_outside_state() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for kind in ["file", "symlink", "permissions"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cache");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("sentinel"), b"unchanged").unwrap();
        match kind {
            "file" => std::fs::write(&root, b"not a directory").unwrap(),
            "symlink" => symlink(&outside, &root).unwrap(),
            _ => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let cache = ChunkCache::open(root.join("chunks"), Some(1024)).unwrap();
        let hash = make_hash(b"value");
        cache.put(hash, Bytes::from_static(b"value"));
        assert!(cache.get(&hash).is_none(), "{kind}");
        let handle = cache.xet_handle();
        let key = make_key(&hash);
        let range = ChunkRange::new(0, 1);
        handle.put(&key, &range, &[0, 5], b"value").await.unwrap();
        assert!(handle.get(&key, &range).await.unwrap().is_none());
        assert_eq!(
            std::fs::read(outside.join("sentinel")).unwrap(),
            b"unchanged"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(!root.join("chunks").exists());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn current_thread_runtime_bypasses_sync_cache_without_panicking() {
    let (_dir, cache) = temp_cache(1024);
    let hash = make_hash(b"value");
    cache.put(hash, Bytes::from_static(b"value"));
    assert!(cache.get(&hash).is_none());
}

#[cfg(unix)]
#[test]
fn private_creation_ignores_permissive_umask() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD: &str = "CRAB_VFS_PRIVATE_CACHE_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "chunk_cache::tests::private_creation_ignores_permissive_umask",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    // SAFETY: only this test runs in the dedicated child process.
    unsafe { libc::umask(0) };
    let (_dir, cache) = temp_cache(1024);
    for path in [cache.dir(), cache.dir().parent().unwrap()] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
