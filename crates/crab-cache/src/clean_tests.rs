use super::*;
use crate::private_fs;

#[tokio::test]
async fn cleanup_preserves_unknown_live_and_database_owners() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let hash = "ab".repeat(32);
    let payloads = [
        format!("chunks/ab/{hash}"),
        format!("shards/ab/{hash}"),
        format!("xorbs/ab/{hash}"),
        format!("ref-transactions/ab/{hash}"),
        format!("stages/ab/{hash}"),
        "manifests/repo.json".into(),
        "manifests/repo.etag".into(),
    ];
    let retained = [
        ".catalog.sqlite",
        ".catalog.sqlite-wal",
        ".catalog.sqlite-shm",
        ".catalog.sqlite-owner",
        "xorb-index/index.sqlite",
        "repos/repo/chunk-index.sqlite",
        "buckets/bucket/index.sqlite",
        "mirrors/repo.git/HEAD",
        "repack/workspace/output",
        "profiles/session.json",
        "bloom.bin",
        "unknown/user-file",
        "chunks/ab/notes.txt",
        "manifests/.tmp-123-1",
    ];
    for path in payloads.iter().map(String::as_str).chain(retained) {
        private_fs::atomic_write(&root, &root.join(path), b"fixture")
            .await
            .unwrap();
    }
    let preview = clean_cache(&root, true, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((preview.files_removed, preview.bytes_reclaimed), (7, 49));
    for path in &payloads {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), b"fixture");
    }
    let report = clean_cache(&root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((report.files_removed, report.bytes_reclaimed), (7, 49));
    assert_eq!(report.retained_entries, retained.len() as u64);
    for path in retained {
        assert_eq!(
            std::fs::read(root.join(path)).unwrap(),
            b"fixture",
            "{path}"
        );
    }
    assert!(payloads.iter().all(|path| !root.join(path).exists()));
}

#[tokio::test]
async fn cleanup_skips_readers_and_preserves_an_inflight_fill() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let path = root.join(format!("xorbs/ab/{}", "ab".repeat(32)));
    private_fs::atomic_write(&root, &path, b"old")
        .await
        .unwrap();
    let reader = private_fs::open_read(&root, &path).await.unwrap();
    let pending = private_fs::PendingFile::new(&root, &path).await.unwrap();
    let report = clean_cache(&root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (
            report.files_removed,
            report.busy_entries,
            report.retained_entries
        ),
        (0, 1, 1)
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    drop(reader);
    pending.commit().await.unwrap();
    let report = clean_cache(&root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report.files_removed, 1);
    assert!(!path.exists());
}

#[tokio::test]
async fn cleanup_rejects_root_symlinks_and_skips_unsafe_payloads() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let outside = temp.path().join("outside");
    let path = root.join(format!("chunks/ab/{}", "ab".repeat(32)));
    private_fs::atomic_write(&root, &path, b"private")
        .await
        .unwrap();
    private_fs::atomic_write(&outside, &outside.join("sentinel"), b"outside")
        .await
        .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&outside, root.join("xorbs")).unwrap();
    let report = clean_cache(&root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((report.files_removed, report.unsafe_entries), (0, 2));
    assert_eq!(std::fs::read(&path).unwrap(), b"private");
    assert_eq!(std::fs::read(outside.join("sentinel")).unwrap(), b"outside");
    let alias = temp.path().join("alias");
    symlink(&root, &alias).unwrap();
    assert!(matches!(
        clean_cache(&alias, false, &CancellationToken::new()).await,
        Err(CacheError::UnsafeRoot { .. })
    ));
}

#[tokio::test]
async fn missing_and_cancelled_cleanup_do_not_create_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("missing");
    let cancel = CancellationToken::new();
    for dry_run in [true, false] {
        assert_eq!(
            clean_cache(&root, dry_run, &cancel)
                .await
                .unwrap()
                .files_removed,
            0
        );
    }
    cancel.cancel();
    assert!(matches!(
        clean_cache(&root, false, &cancel).await,
        Err(CacheError::Cancelled)
    ));
    assert!(!root.exists());
}

#[cfg(feature = "xet-chunk-cache")]
#[tokio::test]
async fn cleanup_removes_ranges_published_by_the_real_range_cache() {
    use xet_client::cas_types::{ChunkRange, Key};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let range_catalog = crate::CacheCatalog::new(root.clone(), 1024 * 1024);
    let handle = crate::XetChunkCacheHandle::open(root.join("chunks"), range_catalog).unwrap();
    let key = Key {
        prefix: "repo".into(),
        hash: crab_xet::hash::compute_data_hash(b"fixture"),
    };
    let range = ChunkRange::new(0, 1);
    handle
        .cache
        .put(&key, &range, &[0, 7], b"fixture")
        .await
        .unwrap();
    let report = clean_cache(&root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report.files_removed, 1);
    assert!(handle.cache.get(&key, &range).await.unwrap().is_none());
}
