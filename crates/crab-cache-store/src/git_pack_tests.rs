use std::sync::{Arc, Mutex};

use crab_cache::LocalCache;
use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use object_store::memory::InMemory;

use super::*;

fn private_tempdir_in(parent: &Path) -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix("git-pack-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent).unwrap()
}

#[derive(Default)]
struct Reads(Mutex<Vec<StorageObservation>>);

impl StorageObserver for Reads {
    fn started(&self, _: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        if observation.bytes_read != 0 {
            self.0.lock().unwrap().push(observation);
        }
    }
}

#[tokio::test]
async fn warm_pack_copy_reads_only_sidecars_from_the_selected_origin() {
    let directory = tempfile::tempdir().unwrap();
    let observer = Arc::new(Reads::default());
    let origin = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let path = object_store::path::Path::from("source");
    let body = Bytes::from_static(b"prefix-pack-index");
    origin.put(&path, body.clone()).await.unwrap();
    let local = Arc::new(LocalCache::with_limits(
        directory.path().join("cache"),
        Some(1024),
        None,
    ));
    let staging = private_tempdir_in(directory.path());
    // Construction-time origin has no data; routing must honor the pinned origin argument.
    let cache = CachingStore::new_with_local_cache(
        Store::new(Arc::new(InMemory::new())),
        crate::CacheConfig::default(),
        local,
    )
    .unwrap();
    let hash = blake3::hash(&body).to_hex().to_string();
    let source = GitPackSource {
        path: &path,
        size: body.len() as u64,
        hash: &hash,
        pack: 7..11,
        sidecars: 12..17,
        pack_hash: blake3::hash(b"pack"),
    };
    for (name, expected_bytes) in [
        ("cold", 9),
        ("warm", 5),
        ("warm-after-destination-write", 5),
    ] {
        observer.0.lock().unwrap().clear();
        let destination = staging.path().join(name);
        assert_eq!(
            read_pack_ranges(
                &origin,
                Some(&cache),
                &source,
                &destination,
                &CancellationToken::new()
            )
            .await
            .unwrap(),
            b"index"[..]
        );
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"pack");
        assert_eq!(
            observer
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|read| read.bytes_read)
                .sum::<u64>(),
            expected_bytes
        );
        if name == "warm" {
            tokio::fs::write(&destination, b"changed destination")
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn corrupt_origin_is_not_persisted_as_a_git_pack() {
    let directory = tempfile::tempdir().unwrap();
    let origin = Store::new(Arc::new(InMemory::new()));
    let path = object_store::path::Path::from("source");
    origin
        .put(&path, Bytes::from_static(b"bad!index"))
        .await
        .unwrap();
    let local = Arc::new(LocalCache::new(directory.path().join("cache")));
    let cache = CachingStore::new_with_local_cache(
        origin.clone(),
        crate::CacheConfig::default(),
        local.clone(),
    )
    .unwrap();
    let source = GitPackSource {
        path: &path,
        size: 9,
        hash: &"a".repeat(64),
        pack: 0..4,
        sidecars: 4..9,
        pack_hash: blake3::hash(b"pack"),
    };
    let result = read_pack_ranges(
        &origin,
        Some(&cache),
        &source,
        &directory.path().join("output"),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result,
        Err(crate::CacheStoreError::Storage(
            StorageError::CorruptObject { .. }
        ))
    ));
    assert_eq!(local.stats().await.unwrap().git_pack_count, 0);
}

#[tokio::test]
async fn unavailable_or_full_cache_preserves_verified_origin_output() {
    let directory = tempfile::tempdir().unwrap();
    let origin = Store::new(Arc::new(InMemory::new()));
    let path = object_store::path::Path::from("source");
    let bytes = Bytes::from_static(b"packindex");
    origin.put(&path, bytes.clone()).await.unwrap();
    let source_hash = blake3::hash(&bytes).to_hex();
    let source = GitPackSource {
        path: &path,
        size: bytes.len() as u64,
        hash: source_hash.as_str(),
        pack: 0..4,
        sidecars: 4..9,
        pack_hash: blake3::hash(b"pack"),
    };
    for name in ["full", "unavailable"] {
        let root = directory.path().join(name);
        if name == "unavailable" {
            tokio::fs::write(&root, b"not a directory").await.unwrap();
        }
        let cache = CachingStore::new_with_local_cache(
            origin.clone(),
            crate::CacheConfig::default(),
            Arc::new(LocalCache::with_limits(
                root.clone(),
                Some(if name == "full" { 0 } else { 1024 }),
                None,
            )),
        )
        .unwrap();
        let destination = directory.path().join(format!("{name}-output"));
        assert_eq!(
            read_pack_ranges(
                &origin,
                Some(&cache),
                &source,
                &destination,
                &CancellationToken::new()
            )
            .await
            .unwrap(),
            b"index"[..]
        );
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"pack");
        assert!(!root.join("git-packs").exists());
    }
}
