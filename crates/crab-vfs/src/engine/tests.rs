use super::*;
use crate::data_plane::{FileIndexResolver, ReconstructionTerm, ShardLoader, XorbFetcher};
use crate::overlay::OverlayStore;
use crate::resolver::OverlayLookup;
use crate::test_support::{create_git_repo_with_blob, write_git_blob};
use crate::verified_set::VerifiedSet;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct NoopFileIndexResolver;

impl FileIndexResolver for NoopFileIndexResolver {
    fn resolve_file_index(
        &self,
        _file_hash: &[u8; 32],
        _shard_hint: Option<&[u8; 32]>,
    ) -> Result<Option<[u8; 32]>> {
        Ok(None)
    }

    fn scan_shard_list_for_file(&self, _file_hash: &[u8; 32]) -> Result<Option<[u8; 32]>> {
        Ok(None)
    }
}

struct NoopShardLoader;

impl ShardLoader for NoopShardLoader {
    fn load_reconstruction_terms(
        &self,
        _shard_hash: &[u8; 32],
        _file_hash: &[u8; 32],
    ) -> Result<Vec<ReconstructionTerm>> {
        Ok(Vec::new())
    }
}

struct NoopXorbFetcher;

impl XorbFetcher for NoopXorbFetcher {
    fn fetch_range(&self, _xorb_hash: &[u8; 32], _range: Range<u64>) -> Result<Vec<u8>> {
        Err(CrabError::NotFound {
            path: "noop xorb fetcher".into(),
        })
    }
}

struct CountingOverlay {
    store: OverlayStore,
    promote_count: AtomicUsize,
    promote_delay: Duration,
}

impl CountingOverlay {
    fn new(store: OverlayStore, promote_delay: Duration) -> Self {
        Self {
            store,
            promote_count: AtomicUsize::new(0),
            promote_delay,
        }
    }
}

impl OverlayLookup for CountingOverlay {
    fn get(&self, path: &str) -> Option<OverlayEntry> {
        OverlayLookup::get(&self.store, path)
    }

    fn list_by_prefix(&self, parent_path: &str) -> Vec<OverlayEntry> {
        self.store.list_by_prefix(parent_path)
    }
}

impl OverlayWriter for CountingOverlay {
    fn get(&self, path: &str) -> Option<OverlayEntry> {
        OverlayLookup::get(self, path)
    }

    fn get_backing_path(&self, path: &str) -> Option<PathBuf> {
        self.store.get_backing_path(path)
    }

    fn create_file(&self, path: &str, mode: u32) -> Result<OverlayEntry> {
        self.store.create_file(path, mode)
    }

    fn write_file(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize> {
        self.store.write_file(path, offset, data)
    }

    fn promote(
        &self,
        path: &str,
        mode: u32,
        content: &[u8],
        source_oid: Option<&str>,
    ) -> Result<OverlayEntry> {
        self.promote_count.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.promote_delay);
        self.store.promote(path, mode, content, source_oid)
    }

    fn remove(&self, path: &str) -> Result<()> {
        self.store.remove(path)
    }

    fn rename(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.store.rename(old_path, new_path)
    }

    fn rename_base_subtree(&self, entries: &[BaseRenameEntry]) -> Result<()> {
        self.store.rename_base_subtree(entries)
    }

    fn mkdir(&self, path: &str, mode: u32) -> Result<()> {
        self.store.mkdir(path, mode)
    }

    fn rmdir(&self, path: &str) -> Result<()> {
        self.store.rmdir(path)
    }

    fn set_mtime(&self, path: &str, mtime_ns: i64) -> Result<()> {
        self.store.set_mtime(path, mtime_ns)
    }

    fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        self.store.set_mode(path, mode)
    }

    fn mutate_content(
        &self,
        path: Option<&str>,
        file: &std::fs::File,
        mtime_ns: i64,
        mutation: &mut dyn FnMut(&std::fs::File) -> Result<()>,
    ) -> Result<()> {
        self.store.mutate_content(path, file, mtime_ns, mutation)
    }

    fn promote_from_file(
        &self,
        path: &str,
        mode: u32,
        size: u64,
        _source_oid: Option<&str>,
    ) -> Result<OverlayEntry> {
        self.promote_count.fetch_add(1, Ordering::SeqCst);
        self.store.promote_from_file(path, mode, size, _source_oid)
    }

    fn backing_path_for(&self, path: &str) -> PathBuf {
        self.store.backing_path_for(path)
    }

    fn create_symlink(&self, path: &str, target: &str, mode: u32) -> Result<OverlayEntry> {
        self.store.create_symlink(path, target, mode)
    }
}

struct TestEngine {
    engine: Arc<VfsEngine>,
    overlay: Arc<CountingOverlay>,
    _root: tempfile::TempDir,
    _cache: tempfile::TempDir,
}

fn test_engine_with_base_file(path: &str) -> TestEngine {
    test_engine_with_nodes(vec![BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: None,
        pointer: None,
        size: 0,
    }])
}

fn test_engine_with_nodes(nodes: Vec<BaseNode>) -> TestEngine {
    let root = tempfile::tempdir().unwrap();
    let snapshot =
        Arc::new(SnapshotStore::open_or_create(&root.path().join("snapshot.sqlite")).unwrap());
    snapshot
        .publish_generation("abc123", "refs/heads/main", &nodes)
        .unwrap();

    let overlay_store =
        OverlayStore::open(&root.path().join("overlay.db"), &root.path().join("upper")).unwrap();
    let overlay = Arc::new(CountingOverlay::new(
        overlay_store,
        Duration::from_millis(50),
    ));
    let overlay_lookup: Arc<dyn OverlayLookup> = overlay.clone();
    let overlay_writer: Arc<dyn OverlayWriter> = overlay.clone();
    let cache_dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(
        crate::ChunkCache::open(cache_dir.path().join("chunks"), Some(1024 * 1024)).unwrap(),
    );
    let hydration = HydrationService::new(
        cache,
        Arc::new(VerifiedSet::new(16)),
        Arc::new(NoopFileIndexResolver),
        Arc::new(NoopShardLoader),
        Arc::new(NoopXorbFetcher),
        None,
        Some(1),
        CancellationToken::new(),
    );
    let resolver = Arc::new(
        FuseResolver::new(
            Arc::clone(&snapshot),
            Some(overlay_lookup),
            1,
            0,
            Some(Arc::clone(&hydration)),
            None,
        )
        .unwrap(),
    );
    let engine = Arc::new(VfsEngine::new(
        resolver,
        Some(overlay_writer),
        hydration,
        None,
        Some(snapshot),
    ));

    TestEngine {
        engine,
        overlay,
        _root: root,
        _cache: cache_dir,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_writeback_drains_before_engine_mutations_are_blocked() {
    let fixture = test_engine_with_base_file("file.txt");
    let writeback = fixture.engine.begin_native_writeback().await;
    let freeze = fixture.engine.quiesce_overlay();
    tokio::pin!(freeze);
    tokio::time::timeout(Duration::from_millis(10), freeze.as_mut())
        .await
        .unwrap_err();
    tokio::time::timeout(
        Duration::from_secs(5),
        fixture.engine.write("file.txt", 0, b"accepted write"),
    )
    .await
    .unwrap()
    .unwrap();
    drop(writeback);
    let _freeze = tokio::time::timeout(Duration::from_secs(5), freeze)
        .await
        .unwrap();
    let backing = fixture.overlay.get_backing_path("file.txt").unwrap();
    assert_eq!(std::fs::read(backing).unwrap(), b"accepted write");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_read_reacquires_a_lease_invalidated_before_io() {
    let fixture = test_engine_with_base_file("empty.txt");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let start = Arc::new(std::sync::Barrier::new(2));
    let writer = {
        let engine = Arc::clone(&fixture.engine);
        let stop = Arc::clone(&stop);
        let start = Arc::clone(&start);
        std::thread::spawn(move || {
            start.wait();
            while !stop.load(Ordering::Acquire) {
                engine.invalidate_overlay_path("empty.txt");
                std::thread::yield_now();
            }
        })
    };
    start.wait();
    let mut failure = None;
    for _ in 0..1000 {
        if let Err(error) = fixture.engine.read("empty.txt", 0, 10).await {
            failure = Some(error);
            break;
        }
    }
    stop.store(true, Ordering::Release);
    writer.join().unwrap();
    assert!(
        failure.is_none(),
        "path read exposed its internal lease race: {failure:?}"
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_base_reads_count_attempts() {
    let fixture = test_engine_with_base_file("empty.txt");
    let held = fixture
        .engine
        .open_file("empty.txt", true, false)
        .await
        .unwrap();
    fixture.engine.read_open_file(&held, 0, 10).await.unwrap();
    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!((metrics.read_at_calls, metrics.base_empty.reads), (1, 1));
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn truncate_to_zero_keeps_local_ownership_after_reconciliation() {
    for descriptor in [false, true] {
        let (_odb, git_dir, oid) = create_git_repo_with_blob(b"before");
        let mut fixture = test_engine_with_nodes(vec![BaseNode {
            path: "file.txt".into(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: Some(oid),
            pointer: None,
            size: 0,
        }]);
        Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
            Some(Arc::new(OdbReader::new(&git_dir).unwrap()));
        if descriptor {
            let mut held = fixture
                .engine
                .open_file("file.txt", true, true)
                .await
                .unwrap();
            fixture
                .engine
                .truncate_open_file(&mut held, Some("file.txt"), 0)
                .await
                .unwrap();
        } else {
            fixture.engine.truncate("file.txt", 0).await.unwrap();
        }
        fixture.overlay.store.reconcile(|_| None).unwrap();
        assert!(
            fixture
                .engine
                .read("file.txt", 0, 100)
                .await
                .unwrap()
                .is_empty(),
            "descriptor={descriptor}"
        );
    }
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_access_upgrade_rejects_replaced_backing() {
    let fixture = test_engine_with_base_file("base.txt");
    fixture.engine.create("held.txt", 0o100_644).await.unwrap();
    fixture.engine.write("held.txt", 0, b"old").await.unwrap();
    let mut held = fixture
        .engine
        .open_file("held.txt", true, false)
        .await
        .unwrap();
    fixture.engine.unlink("held.txt").await.unwrap();
    fixture.engine.create("held.txt", 0o100_644).await.unwrap();
    assert!(matches!(
        held.enable_access(&fixture.engine, Some("held.txt"), true, true)
            .await,
        Err(CrabError::NotFound { .. })
    ));
    assert_eq!(
        fixture.engine.read_open_file(&held, 0, 100).await.unwrap(),
        b"old".as_slice()
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn rename_no_replace_preserves_both_existing_files() {
    let fixture = test_engine_with_base_file("base.txt");
    for (path, content) in [
        ("from.txt", b"source".as_slice()),
        ("to.txt", b"target".as_slice()),
    ] {
        fixture.engine.create(path, 0o100_644).await.unwrap();
        fixture.engine.write(path, 0, content).await.unwrap();
    }
    assert!(
        matches!(fixture.engine.rename_no_replace("from.txt", "to.txt").await,
        Err(CrabError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(
        (
            fixture.engine.read("from.txt", 0, 100).await.unwrap(),
            fixture.engine.read("to.txt", 0, 100).await.unwrap()
        ),
        (Bytes::from_static(b"source"), Bytes::from_static(b"target"))
    );
    fixture
        .engine
        .rename_no_replace("from.txt", "absent.txt")
        .await
        .unwrap();
    assert_eq!(
        fixture.engine.read("absent.txt", 0, 100).await.unwrap(),
        b"source".as_slice()
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_does_not_write_a_reused_path() {
    let fixture = test_engine_with_base_file("base.txt");
    fixture.engine.create("held.txt", 0o100_644).await.unwrap();
    fixture.engine.write("held.txt", 0, b"old").await.unwrap();
    let mut held = fixture
        .engine
        .open_file("held.txt", true, true)
        .await
        .unwrap();
    fixture.engine.unlink("held.txt").await.unwrap();
    fixture.engine.create("held.txt", 0o100_644).await.unwrap();
    fixture.engine.write("held.txt", 0, b"new").await.unwrap();
    fixture
        .engine
        .write_open_file(&mut held, Some("held.txt"), 0, b"OLD")
        .await
        .unwrap();
    assert_eq!(
        (
            fixture.engine.read_open_file(&held, 0, 100).await.unwrap(),
            fixture.engine.read("held.txt", 0, 100).await.unwrap()
        ),
        (Bytes::from_static(b"OLD"), Bytes::from_static(b"new")),
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_keeps_git_bytes_after_snapshot_replacement() {
    let (_odb, git_dir, old_oid) = create_git_repo_with_blob(b"old");
    let new_oid = write_git_blob(&git_dir, b"new longer bytes");
    let node = BaseNode {
        path: "file.txt".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(old_oid),
        pointer: None,
        size: 0,
    };
    let mut fixture = test_engine_with_nodes(vec![node.clone()]);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
        Some(Arc::new(OdbReader::new(&git_dir).unwrap()));
    let mut held = fixture
        .engine
        .open_file("file.txt", true, true)
        .await
        .unwrap();
    fixture
        .engine
        .snapshot
        .as_ref()
        .unwrap()
        .publish_generation(
            "next",
            "refs/heads/main",
            &[BaseNode {
                object_oid: Some(new_oid),
                ..node
            }],
        )
        .unwrap();
    fixture
        .engine
        .resolver
        .set_generation(2, 0, Some(Arc::clone(&fixture.engine.hydration)), None)
        .unwrap();
    assert_eq!(
        fixture.engine.read_open_file(&held, 0, 100).await.unwrap(),
        b"old".as_slice()
    );
    fixture
        .engine
        .write_open_file(&mut held, Some("file.txt"), 0, b"OLD")
        .await
        .unwrap();
    assert_eq!(
        (
            fixture.engine.read_open_file(&held, 0, 100).await.unwrap(),
            fixture.engine.read("file.txt", 0, 100).await.unwrap()
        ),
        (
            Bytes::from_static(b"OLD"),
            Bytes::from_static(b"new longer bytes")
        ),
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_write_survives_base_reconciliation() {
    let (_odb, git_dir, oid) = create_git_repo_with_blob(b"before");
    let mut fixture = test_engine_with_nodes(vec![BaseNode {
        path: "file.txt".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(oid),
        pointer: None,
        size: 0,
    }]);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
        Some(Arc::new(OdbReader::new(&git_dir).unwrap()));
    let mut held = fixture
        .engine
        .open_file("file.txt", true, true)
        .await
        .unwrap();
    fixture
        .engine
        .write_open_file(&mut held, Some("file.txt"), 0, b"edited")
        .await
        .unwrap();
    fixture.overlay.store.reconcile(|_| None).unwrap();
    assert_eq!(
        fixture.engine.read("file.txt", 0, 100).await.unwrap(),
        b"edited".as_slice()
    );
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn publication_freeze_rejects_content_changes_before_file_io() {
    for operation in 0..3 {
        let fixture = test_engine_with_base_file("base.txt");
        fixture.engine.create("held.txt", 0o100_644).await.unwrap();
        fixture
            .engine
            .write("held.txt", 0, b"before")
            .await
            .unwrap();
        let mut held = fixture
            .engine
            .open_file("held.txt", true, true)
            .await
            .unwrap();
        let backing = fixture.overlay.get_backing_path("held.txt").unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let overlay = OverlayStore::open(
            &fixture._root.path().join("overlay.db"),
            &fixture._root.path().join("upper"),
        )
        .unwrap();
        let freezer = std::thread::spawn(move || {
            let _freeze = overlay.freeze_writes().unwrap();
            ready_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let result = match operation {
            0 => fixture
                .engine
                .write_open_file(&mut held, Some("held.txt"), 0, b"WRONG!")
                .await
                .map(|_| ()),
            1 => {
                fixture
                    .engine
                    .truncate_open_file(&mut held, Some("held.txt"), 0)
                    .await
            }
            _ => fixture.engine.truncate("held.txt", 0).await,
        };
        drop(release_tx);
        freezer.join().unwrap();
        assert_eq!(
            (result.is_err(), std::fs::read(&backing).unwrap()),
            (true, b"before".to_vec()),
            "operation={operation}"
        );
    }
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn open_file_sync_returns_the_descriptor_error() {
    let fixture = test_engine_with_base_file("base.txt");
    fixture.engine.create("fault.txt", 0o100_644).await.unwrap();
    let backing = fixture.overlay.get_backing_path("fault.txt").unwrap();
    std::fs::remove_file(&backing).unwrap();
    std::os::unix::fs::symlink("/dev/null", &backing).unwrap();
    let held = fixture
        .engine
        .open_file("fault.txt", true, false)
        .await
        .unwrap();
    assert!(matches!(
        fixture.engine.sync_open_file(&held, false),
        Err(CrabError::Io(_))
    ));
}

// --- read_file_range tests ---

#[test]
fn mutation_locks_include_all_ancestors() {
    assert_eq!(
        mutation_lock_paths("/models/checkpoints/model.bin"),
        vec![
            "models".to_owned(),
            "models/checkpoints".to_owned(),
            "models/checkpoints/model.bin".to_owned()
        ]
    );
}

#[test]
fn rename_locks_intersect_descendant_mutations() {
    let rename_locks = rename_lock_paths("models", "renamed-models")
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    let write_locks = mutation_lock_paths("models/checkpoints/model.bin")
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();

    assert!(rename_locks.contains("models"));
    assert!(write_locks.contains("models"));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_control_waiter_retains_transition_until_owned_work_finishes() {
    let fixture = test_engine_with_base_file("file.txt");
    let engine = Arc::clone(&fixture.engine);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let notify = Arc::clone(&entered);
    let resume = Arc::clone(&release);
    let owner = Arc::clone(&engine);
    let caller = tokio::spawn(async move {
        engine
            .run_control(async move {
                let _reset = owner.begin_overlay_reset().await;
                notify.notify_one();
                resume.notified().await;
                Ok(())
            })
            .await
    });
    entered.notified().await;
    caller.abort();
    let _ = caller.await;
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            fixture.engine.shutdown_background()
        )
        .await
        .is_err()
    );
    assert!(matches!(
        fixture.engine.run_control(async { Ok(()) }).await,
        Err(CrabError::Cancelled)
    ));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), fixture.engine.shutdown_background())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_first_writes_promote_base_file_once() {
    let fixture = test_engine_with_base_file("large.bin");

    let first = fixture.engine.write("large.bin", 0, b"A");
    let second = fixture.engine.write("large.bin", 1, b"B");
    let (first, second) = tokio::join!(first, second);

    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap(), 1);
    assert_eq!(fixture.overlay.promote_count.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn overlay_reset_rejects_mutation_started_during_reset() {
    let fixture = test_engine_with_base_file("large.bin");
    let reset = fixture.engine.begin_overlay_reset().await;
    let mutation = fixture.engine.begin_overlay_mutation();
    tokio::pin!(mutation);

    assert!(
        tokio::time::timeout(Duration::from_millis(10), mutation.as_mut())
            .await
            .is_err()
    );

    drop(reset);
    let result = mutation.await;
    assert!(
        matches!(result, Err(CrabError::Forbidden { path }) if path.contains("overlay reset raced"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rmdir_rejects_non_empty_base_directory() {
    let fixture = test_engine_with_nodes(vec![
        BaseNode {
            path: "dir".to_owned(),
            node_type: NodeType::Dir,
            mode: 0o040_755,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "dir/file.txt".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
    ]);

    let err = fixture.engine.rmdir("dir").await.unwrap_err();

    assert!(
        matches!(err, CrabError::Forbidden { path } if path.starts_with("directory not empty:"))
    );
    assert!(fixture.engine.resolver.resolve_path("dir").is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn set_mtime_promotes_base_file() {
    let fixture = test_engine_with_base_file("touch.bin");
    let mtime_ns = 1_800_000_123_456_789_000;

    fixture
        .engine
        .set_mtime("touch.bin", mtime_ns)
        .await
        .unwrap();

    let entry = OverlayLookup::get(fixture.overlay.as_ref(), "touch.bin").unwrap();
    assert_eq!(entry.mtime_ns, mtime_ns);
    assert_eq!(fixture.overlay.promote_count.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_mode_promotes_base_file() {
    let fixture = test_engine_with_base_file("script.sh");

    fixture.engine.set_mode("script.sh", 0o755).await.unwrap();

    let entry = OverlayLookup::get(fixture.overlay.as_ref(), "script.sh").unwrap();
    assert_eq!(entry.mode & 0o777, 0o755);
    assert_eq!(fixture.overlay.promote_count.load(Ordering::SeqCst), 1);
}

#[test]
fn base_pointer_read_lease_uses_content_identity() {
    let pointer = crab_types::pointer::Pointer {
        file_hash: [9; 32],
        size: 64 * 1024 * 1024,
        shard_hint: Some([4; 32]),
    };
    let fixture = test_engine_with_nodes(vec![BaseNode {
        path: "model.bin".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("pointer-blob-oid".to_owned()),
        pointer: Some(crate::blob::FilePointer::Crab(pointer.clone())),
        size: pointer.size,
    }]);

    let lease = fixture.engine.open_read("model.bin").unwrap();

    assert_eq!(
        lease.key(),
        &ReadSourceKey::BasePointer {
            generation: 1,
            overlay_version: 0,
            file_hash: crate::blob::PointerIdentity::Crab(pointer.file_hash),
            size: pointer.size,
        }
    );
    assert_eq!(lease.known_size(), Some(pointer.size));
}

#[test]
fn unknown_pointer_blob_is_classified_before_direct_read() {
    let pointer = crab_types::pointer::Pointer {
        file_hash: [9; 32],
        size: 64 * 1024 * 1024,
        shard_hint: Some([4; 32]),
    };
    let (_odb_root, git_dir, oid) = create_git_repo_with_blob(&pointer.serialize());
    let mut fixture = test_engine_with_nodes(vec![BaseNode {
        path: "model.bin".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(oid),
        pointer: None,
        size: 0,
    }]);
    let reader = OdbReader::new(&git_dir).unwrap();
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader = Some(Arc::new(reader));

    let lease = fixture.engine.open_read("model.bin").unwrap();

    assert_eq!(
        lease.key(),
        &ReadSourceKey::BasePointer {
            generation: 1,
            overlay_version: 0,
            file_hash: crate::blob::PointerIdentity::Crab(pointer.file_hash),
            size: pointer.size,
        }
    );
    let classified = fixture
        .engine
        .snapshot
        .as_ref()
        .unwrap()
        .get_node(1, "model.bin")
        .unwrap()
        .unwrap();
    assert_eq!(classified.pointer, Some(pointer.into()));
}

#[test]
fn empty_base_file_read_lease_has_zero_size_identity() {
    let fixture = test_engine_with_base_file("empty.txt");

    let lease = fixture.engine.open_read("empty.txt").unwrap();

    assert_eq!(
        lease.key(),
        &ReadSourceKey::BaseEmpty {
            generation: 1,
            overlay_version: 0,
            path: "empty.txt".to_owned(),
        }
    );
    assert_eq!(lease.known_size(), Some(0));
}

#[test]
fn base_blob_read_lease_uses_oid_identity() {
    let fixture = test_engine_with_nodes(vec![BaseNode {
        path: "small.bin".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("0123456789abcdef".to_owned()),
        pointer: None,
        size: 0,
    }]);

    let lease = fixture.engine.open_read("small.bin").unwrap();

    assert_eq!(
        lease.key(),
        &ReadSourceKey::BaseBlob {
            generation: 1,
            overlay_version: 0,
            object_oid: "0123456789abcdef".to_owned(),
            known_size: None,
        }
    );
    assert_eq!(lease.known_size(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn overlay_file_read_lease_uses_overlay_identity() {
    let fixture = test_engine_with_base_file("mutable.bin");

    fixture
        .engine
        .write("mutable.bin", 0, b"overlay")
        .await
        .unwrap();
    let entry = OverlayLookup::get(fixture.overlay.as_ref(), "mutable.bin").unwrap();
    let lease = fixture.engine.open_read("mutable.bin").unwrap();

    assert_eq!(
        lease.key(),
        &ReadSourceKey::OverlayFile {
            path: "mutable.bin".to_owned(),
            overlay_version: 1,
            size: entry.size,
            mtime_ns: entry.mtime_ns,
        }
    );
    assert_eq!(lease.known_size(), Some(7));
}

#[tokio::test(flavor = "multi_thread")]
async fn read_metrics_classify_per_lease_read_patterns() {
    let fixture = test_engine_with_base_file("empty.txt");
    let lease = fixture.engine.open_read("empty.txt").unwrap();

    fixture.engine.read_at(&lease, 0, 1).await.unwrap();
    fixture.engine.read_at(&lease, 1, 1).await.unwrap();
    fixture.engine.read_at(&lease, 3, 1).await.unwrap();
    fixture.engine.read_at(&lease, 5, 1).await.unwrap();
    fixture.engine.read_at(&lease, 5, 1).await.unwrap();

    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.open_read_calls, 1);
    assert_eq!(metrics.read_at_calls, 5);
    assert_eq!(metrics.base_empty.reads, 5);
    assert_eq!(metrics.base_empty.adaptive.first, 1);
    assert_eq!(metrics.base_empty.adaptive.sequential, 1);
    assert_eq!(metrics.base_empty.adaptive.random, 1);
    assert_eq!(metrics.base_empty.adaptive.strided, 1);
    assert_eq!(metrics.base_empty.adaptive.repeated, 1);
}

#[test]
fn read_pattern_prefetches_sequential_next_window() {
    let pattern = ReadPatternState::default();

    assert_eq!(
        pattern.record_read(0, 4096),
        AdaptiveReadDecision {
            class: AdaptiveReadClass::First,
            prefetch: None,
        }
    );
    assert_eq!(
        pattern.record_read(4096, 4096),
        AdaptiveReadDecision {
            class: AdaptiveReadClass::Sequential,
            prefetch: Some(AdaptivePrefetch::NextWindow),
        }
    );
}

#[test]
fn read_pattern_prefetches_one_strided_target_window() {
    let pattern = ReadPatternState::default();

    assert_eq!(pattern.record_read(0, 4096).class, AdaptiveReadClass::First);
    assert_eq!(
        pattern.record_read(16 * 1024, 4096).class,
        AdaptiveReadClass::Random
    );
    assert_eq!(
        pattern.record_read(32 * 1024, 4096),
        AdaptiveReadDecision {
            class: AdaptiveReadClass::Strided,
            prefetch: Some(AdaptivePrefetch::TargetWindow {
                offset: 48 * 1024,
                size: 4096,
            }),
        }
    );
}

#[test]
fn read_pattern_keeps_repeated_and_random_reads_unspeculative() {
    let pattern = ReadPatternState::default();

    assert_eq!(pattern.record_read(0, 4096).class, AdaptiveReadClass::First);
    assert_eq!(
        pattern.record_read(0, 4096),
        AdaptiveReadDecision {
            class: AdaptiveReadClass::Repeated,
            prefetch: None,
        }
    );
    assert_eq!(
        pattern.record_read(24 * 1024, 4096),
        AdaptiveReadDecision {
            class: AdaptiveReadClass::Random,
            prefetch: None,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn source_cache_reuses_read_lease_state_across_opens() {
    let fixture = test_engine_with_base_file("empty.txt");

    let first = fixture.engine.open_read("empty.txt").unwrap();
    fixture.engine.read_at(&first, 0, 1).await.unwrap();
    let second = fixture.engine.open_read("empty.txt").unwrap();
    fixture.engine.read_at(&second, 1, 1).await.unwrap();

    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.open_read_calls, 2);
    assert_eq!(metrics.source_cache_entries, 1);
    assert_eq!(metrics.source_cache_hits, 1);
    assert_eq!(metrics.resolver_calls_avoided, 1);
    assert_eq!(metrics.source_cache_misses, 1);
    assert_eq!(metrics.base_empty.adaptive.first, 1);
    assert_eq!(metrics.base_empty.adaptive.sequential, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn source_cache_invalidates_after_overlay_mutation() {
    let fixture = test_engine_with_base_file("mutable.bin");

    let lease = fixture.engine.open_read("mutable.bin").unwrap();
    assert_eq!(
        fixture.engine.read_metrics_snapshot().source_cache_entries,
        1
    );

    fixture.engine.write("mutable.bin", 0, b"A").await.unwrap();

    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.source_cache_entries, 0);
    assert_eq!(metrics.source_cache_invalidations, 1);
    let err = fixture.engine.read_at(&lease, 0, 1).await.unwrap_err();
    assert!(
        matches!(err, CrabError::Internal(message) if message.contains("stale VFS read lease overlay view"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn source_cache_keeps_unrelated_read_source_after_overlay_mutation() {
    let fixture = test_engine_with_nodes(vec![
        BaseNode {
            path: "changed.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "unchanged.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
    ]);

    let changed = fixture.engine.open_read("changed.bin").unwrap();
    let unchanged = fixture.engine.open_read("unchanged.bin").unwrap();

    fixture.engine.write("changed.bin", 0, b"A").await.unwrap();

    assert_stale_read_lease(fixture.engine.read_at(&changed, 0, 1).await);
    fixture.engine.read_at(&unchanged, 0, 1).await.unwrap();
    fixture.engine.open_read("unchanged.bin").unwrap();

    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.source_cache_entries, 1);
    assert_eq!(metrics.source_cache_hits, 1);
    assert_eq!(metrics.source_cache_invalidations, 1);
    assert_eq!(metrics.source_cache_stale_evictions, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn source_cache_invalidates_renamed_subtree_without_dropping_sibling() {
    let fixture = test_engine_with_nodes(vec![
        BaseNode {
            path: "models".to_owned(),
            node_type: NodeType::Dir,
            mode: 0o040_755,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "models/model.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "sibling.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
    ]);

    let moved = fixture.engine.open_read("models/model.bin").unwrap();
    fixture.engine.open_read("sibling.bin").unwrap();

    fixture
        .engine
        .rename("models", "renamed-models")
        .await
        .unwrap();

    assert_stale_read_lease(fixture.engine.read_at(&moved, 0, 1).await);
    fixture.engine.open_read("sibling.bin").unwrap();

    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.source_cache_entries, 1);
    assert_eq!(metrics.source_cache_hits, 1);
    assert_eq!(metrics.source_cache_invalidations, 2);
}

#[test]
fn overlay_invalidation_events_compact_to_full_reset_when_map_fills() {
    let fixture = test_engine_with_base_file("seed.bin");

    for i in 0..=MAX_OVERLAY_INVALIDATION_ENTRIES {
        fixture
            .engine
            .invalidate_overlay_path(&format!("file-{i}.bin"));
    }

    assert_eq!(fixture.engine.overlay_path_versions.len(), 0);
    assert_eq!(fixture.engine.overlay_subtree_versions.len(), 0);
    assert!(fixture.engine.overlay_reset_version.load(Ordering::Acquire) > 0);
    assert_eq!(
        fixture
            .engine
            .read_metrics_snapshot()
            .invalidation_compacted_full_resets,
        1
    );
}

#[test]
fn vfs_invalidation_events_drive_cache_and_metrics() {
    let fixture = test_engine_with_nodes(vec![
        BaseNode {
            path: "dir".to_owned(),
            node_type: NodeType::Dir,
            mode: 0o040_755,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "dir/a.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "other.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 0,
        },
    ]);

    fixture.engine.open_read("dir/a.bin").unwrap();
    fixture.engine.open_read("other.bin").unwrap();

    fixture
        .engine
        .apply_invalidation(VfsInvalidation::PathChanged {
            path: "dir/a.bin".to_owned(),
        });
    let path_metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(path_metrics.invalidation_path_events, 1);
    assert_eq!(path_metrics.source_cache_entries, 1);

    fixture.engine.open_read("dir/a.bin").unwrap();
    fixture
        .engine
        .apply_invalidation(VfsInvalidation::SubtreeRenamed {
            old_path: "dir".to_owned(),
            new_path: "renamed-dir".to_owned(),
        });
    let rename_metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(rename_metrics.invalidation_rename_events, 1);
    assert_eq!(rename_metrics.source_cache_entries, 1);

    fixture
        .engine
        .apply_invalidation(VfsInvalidation::SnapshotGenerationChanged {
            old_generation: Some(1),
            new_generation: 2,
        });
    let generation_metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(generation_metrics.invalidation_generation_events, 1);
    assert_eq!(generation_metrics.source_cache_entries, 0);

    fixture
        .engine
        .apply_invalidation(VfsInvalidation::SubtreeRemoved {
            path: "dir".to_owned(),
        });
    fixture
        .engine
        .apply_invalidation(VfsInvalidation::OverlayReset);
    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.invalidation_subtree_events, 1);
    assert_eq!(metrics.invalidation_overlay_reset_events, 1);
}

#[test]
fn source_cache_evicts_stale_generation_on_open() {
    let fixture = test_engine_with_base_file("empty.txt");

    fixture.engine.open_read("empty.txt").unwrap();
    fixture
        .engine
        .snapshot
        .as_ref()
        .unwrap()
        .publish_generation("next", "refs/heads/main", &[])
        .unwrap();
    fixture
        .engine
        .resolver
        .set_generation(2, 0, Some(Arc::clone(&fixture.engine.hydration)), None)
        .unwrap();
    let Err(err) = fixture.engine.open_read("empty.txt") else {
        panic!("stale generation unexpectedly opened a cached read lease");
    };

    assert!(matches!(err, CrabError::NotFound { .. }));
    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.stale_generation_rejections, 1);
    assert_eq!(metrics.source_cache_entries, 0);
    assert_eq!(metrics.source_cache_misses, 2);
    assert_eq!(metrics.source_cache_stale_evictions, 1);
}

async fn read_cached_lease_after_signal(
    engine: Arc<VfsEngine>,
    lease: VfsReadLease,
    signal: tokio::sync::oneshot::Receiver<()>,
) -> Result<Bytes> {
    signal.await.unwrap();
    engine.read_at(&lease, 0, 8).await
}

fn assert_stale_read_lease(result: Result<Bytes>) {
    let Err(error) = result else {
        panic!("cached read lease remained readable after mutation");
    };
    assert!(VfsEngine::is_stale_read_lease_error(&error));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_read_lease_stales_after_concurrent_write() {
    let fixture = test_engine_with_base_file("race.bin");
    let lease = fixture.engine.open_read("race.bin").unwrap();
    let engine = Arc::clone(&fixture.engine);
    let (signal, wait_for_mutation) = tokio::sync::oneshot::channel();

    let read = tokio::spawn(read_cached_lease_after_signal(
        Arc::clone(&engine),
        lease,
        wait_for_mutation,
    ));
    assert_eq!(engine.write("race.bin", 0, b"A").await.unwrap(), 1);
    assert!(signal.send(()).is_ok());

    assert_stale_read_lease(read.await.unwrap());
    assert_eq!(&engine.read("race.bin", 0, 8).await.unwrap()[..], b"A");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_read_lease_stales_after_concurrent_truncate() {
    let fixture = test_engine_with_base_file("race.bin");
    fixture
        .engine
        .write("race.bin", 0, b"abcdef")
        .await
        .unwrap();
    let lease = fixture.engine.open_read("race.bin").unwrap();
    let engine = Arc::clone(&fixture.engine);
    let (signal, wait_for_mutation) = tokio::sync::oneshot::channel();

    let read = tokio::spawn(read_cached_lease_after_signal(
        Arc::clone(&engine),
        lease,
        wait_for_mutation,
    ));
    engine.truncate("race.bin", 2).await.unwrap();
    assert!(signal.send(()).is_ok());

    assert_stale_read_lease(read.await.unwrap());
    assert_eq!(&engine.read("race.bin", 0, 8).await.unwrap()[..], b"ab");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_read_lease_stales_after_concurrent_rename() {
    let fixture = test_engine_with_base_file("old.bin");
    let lease = fixture.engine.open_read("old.bin").unwrap();
    let engine = Arc::clone(&fixture.engine);
    let (signal, wait_for_mutation) = tokio::sync::oneshot::channel();

    let read = tokio::spawn(read_cached_lease_after_signal(
        Arc::clone(&engine),
        lease,
        wait_for_mutation,
    ));
    engine.rename("old.bin", "new.bin").await.unwrap();
    assert!(signal.send(()).is_ok());

    assert_stale_read_lease(read.await.unwrap());
    assert!(engine.resolver.resolve_path("old.bin").is_err());
    assert!(engine.resolver.resolve_path("new.bin").is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_read_lease_stales_after_concurrent_remove() {
    let fixture = test_engine_with_base_file("remove.bin");
    let lease = fixture.engine.open_read("remove.bin").unwrap();
    let engine = Arc::clone(&fixture.engine);
    let (signal, wait_for_mutation) = tokio::sync::oneshot::channel();

    let read = tokio::spawn(read_cached_lease_after_signal(
        Arc::clone(&engine),
        lease,
        wait_for_mutation,
    ));
    engine.unlink("remove.bin").await.unwrap();
    assert!(signal.send(()).is_ok());

    assert_stale_read_lease(read.await.unwrap());
    assert!(engine.resolver.resolve_path("remove.bin").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn overlay_read_lease_stales_after_write() {
    let fixture = test_engine_with_base_file("mutable.bin");

    fixture.engine.write("mutable.bin", 0, b"A").await.unwrap();
    let lease = fixture.engine.open_read("mutable.bin").unwrap();
    let before = lease.key().clone();

    fixture.engine.write("mutable.bin", 1, b"B").await.unwrap();

    let err = fixture.engine.read_at(&lease, 0, 2).await.unwrap_err();
    assert!(
        matches!(err, CrabError::Internal(message) if message.contains("stale VFS read lease"))
    );
    assert_eq!(
        fixture
            .engine
            .read_metrics_snapshot()
            .stale_overlay_file_rejections,
        1
    );

    let after = fixture.engine.open_read("mutable.bin").unwrap();
    assert_ne!(&before, after.key());
}

#[tokio::test(flavor = "multi_thread")]
async fn base_read_lease_stales_after_overlay_promotion() {
    let fixture = test_engine_with_base_file("mutable.bin");

    let lease = fixture.engine.open_read("mutable.bin").unwrap();

    fixture.engine.write("mutable.bin", 0, b"A").await.unwrap();

    let err = fixture.engine.read_at(&lease, 0, 1).await.unwrap_err();
    assert!(
        matches!(err, CrabError::Internal(message) if message.contains("stale VFS read lease overlay view"))
    );
    assert_eq!(
        fixture
            .engine
            .read_metrics_snapshot()
            .stale_overlay_view_rejections,
        1
    );
}

#[test]
fn stale_read_lease_errors_are_retryable() {
    assert!(VfsEngine::is_stale_read_lease_error(&CrabError::Internal(
        STALE_READ_LEASE_GENERATION.into()
    )));
    assert!(VfsEngine::is_stale_read_lease_error(&CrabError::Internal(
        STALE_READ_LEASE_OVERLAY_VIEW.into()
    )));
    assert!(VfsEngine::is_stale_read_lease_error(&CrabError::Internal(
        STALE_READ_LEASE_OVERLAY_FILE.into()
    )));
    assert!(!VfsEngine::is_stale_read_lease_error(&CrabError::Internal(
        "other".into()
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn truncate_zero_pointer_base_file_skips_hydration() {
    let fixture = test_engine_with_nodes(vec![BaseNode {
        path: "model.bin".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("pointer-blob-oid".to_owned()),
        pointer: Some(crate::blob::FilePointer::Crab(
            crab_types::pointer::Pointer {
                file_hash: [42; 32],
                size: 8 * 1024 * 1024 * 1024,
                shard_hint: None,
            },
        )),
        size: 8 * 1024 * 1024 * 1024,
    }]);

    fixture.engine.truncate("model.bin", 0).await.unwrap();

    let entry = OverlayLookup::get(fixture.overlay.as_ref(), "model.bin").unwrap();
    let backing = fixture.overlay.get_backing_path("model.bin").unwrap();
    assert_eq!(entry.size, 0);
    assert!(std::fs::read(backing).unwrap().is_empty());

    fixture
        .overlay
        .store
        .reconcile(|path| {
            (path == "model.bin").then(|| crate::overlay::ReconcileBaseInfo {
                is_dir: false,
                object_oid: Some("pointer-blob-oid".to_owned()),
            })
        })
        .unwrap();
    assert!(OverlayLookup::get(fixture.overlay.as_ref(), "model.bin").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn write_after_truncate_zero_pointer_base_file_uses_empty_overlay() {
    let fixture = test_engine_with_nodes(vec![BaseNode {
        path: "model.bin".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: None,
        pointer: Some(crate::blob::FilePointer::Crab(
            crab_types::pointer::Pointer {
                file_hash: [7; 32],
                size: 4 * 1024 * 1024 * 1024,
                shard_hint: None,
            },
        )),
        size: 4 * 1024 * 1024 * 1024,
    }]);

    fixture.engine.truncate("model.bin", 0).await.unwrap();
    fixture
        .engine
        .write("model.bin", 0, b"replacement")
        .await
        .unwrap();

    let backing = fixture.overlay.get_backing_path("model.bin").unwrap();
    assert_eq!(std::fs::read(backing).unwrap(), b"replacement");
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_base_directory_records_metadata_without_promoting_children() {
    let fixture = test_engine_with_nodes(vec![
        BaseNode {
            path: "models".to_owned(),
            node_type: NodeType::Dir,
            mode: 0o040_755,
            object_oid: None,
            pointer: None,
            size: 0,
        },
        BaseNode {
            path: "models/model.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: None,
            pointer: None,
            size: 1024,
        },
    ]);

    fixture
        .engine
        .rename("models", "renamed-models")
        .await
        .unwrap();

    assert_eq!(fixture.overlay.promote_count.load(Ordering::SeqCst), 0);
    assert!(fixture.engine.resolver.resolve_path("models").is_err());
    assert!(
        fixture
            .engine
            .resolver
            .resolve_path("renamed-models/model.bin")
            .is_ok()
    );
    assert!(
        fixture
            .overlay
            .store
            .get_backing_path("renamed-models/model.bin")
            .is_none()
    );
}

#[test]
fn read_file_range_full_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt");
    std::fs::write(&path, b"hello world").unwrap();

    let data = read_file_range(&path, 0, 100).unwrap();
    assert_eq!(&data[..], b"hello world");
}

#[test]
fn read_file_range_with_offset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt");
    std::fs::write(&path, b"hello world").unwrap();

    let data = read_file_range(&path, 6, 100).unwrap();
    assert_eq!(&data[..], b"world");
}

#[test]
fn read_file_range_partial() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt");
    std::fs::write(&path, b"hello world").unwrap();

    let data = read_file_range(&path, 0, 5).unwrap();
    assert_eq!(&data[..], b"hello");
}

#[test]
fn read_file_range_offset_past_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt");
    std::fs::write(&path, b"hello").unwrap();

    let data = read_file_range(&path, 100, 10).unwrap();
    assert!(data.is_empty());
}

#[test]
fn read_file_range_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.txt");

    let err = read_file_range(&path, 0, 10).unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

// --- saturating_u32 tests ---

#[test]
fn saturating_u32_within_range() {
    assert_eq!(saturating_u32(42), 42);
    assert_eq!(saturating_u32(u64::from(u32::MAX)), u32::MAX);
}

#[test]
fn saturating_u32_overflow() {
    assert_eq!(saturating_u32(u64::from(u32::MAX) + 1), u32::MAX);
    assert_eq!(saturating_u32(u64::MAX), u32::MAX);
}

#[test]
fn exact_attributes_keep_one_generation_during_concurrent_swaps() {
    let (_root, git_dir, old_oid) = create_git_repo_with_blob(b"old");
    let new_oid = write_git_blob(&git_dir, b"new longer bytes");
    let node = BaseNode {
        path: "file.txt".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(old_oid),
        pointer: None,
        size: 0,
    };
    let mut fixture = test_engine_with_nodes(vec![node.clone()]);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
        Some(Arc::new(OdbReader::new(&git_dir).unwrap()));
    fixture
        .engine
        .resolver
        .set_generation(1, 100, Some(Arc::clone(&fixture.engine.hydration)), None)
        .unwrap();
    let _first_view = fixture.engine.resolver.capture_view();
    fixture
        .engine
        .snapshot
        .as_ref()
        .unwrap()
        .publish_generation(
            "next",
            "refs/heads/main",
            &[BaseNode {
                object_oid: Some(new_oid),
                ..node
            }],
        )
        .unwrap();
    fixture
        .engine
        .resolver
        .set_generation(2, 200, Some(Arc::clone(&fixture.engine.hydration)), None)
        .unwrap();
    let _second_view = fixture.engine.resolver.capture_view();
    let resolver = Arc::clone(&fixture.engine.resolver);
    let hydration = Arc::clone(&fixture.engine.hydration);
    let ready = Arc::new(std::sync::Barrier::new(2));
    let writer_ready = Arc::clone(&ready);
    let writer = std::thread::spawn(move || {
        writer_ready.wait();
        for _ in 0..5_000 {
            resolver
                .set_generation(1, 100, Some(Arc::clone(&hydration)), None)
                .unwrap();
            resolver
                .set_generation(2, 200, Some(Arc::clone(&hydration)), None)
                .unwrap();
        }
    });
    ready.wait();
    for _ in 0..5_000 {
        let (_, size, _, timestamp) = fixture.engine.getattr("file.txt").unwrap();
        assert!(matches!((size, timestamp), (3, 100) | (16, 200)));
    }
    writer.join().unwrap();
}

#[test]
fn late_blob_classification_preserves_newer_snapshot_metadata() {
    let (_root, git_dir, old_oid) = create_git_repo_with_blob(b"old");
    let new_oid = write_git_blob(&git_dir, b"new longer bytes");
    let old_node = BaseNode {
        path: "file.txt".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(old_oid),
        pointer: None,
        size: 0,
    };
    let mut fixture = test_engine_with_nodes(vec![old_node.clone()]);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
        Some(Arc::new(OdbReader::new(&git_dir).unwrap()));
    let old_view = fixture.engine.resolver.capture_view();
    let snapshot = fixture.engine.snapshot.as_ref().unwrap();
    snapshot
        .publish_generation(
            "next",
            "refs/heads/main",
            &[BaseNode {
                object_oid: Some(new_oid),
                ..old_node.clone()
            }],
        )
        .unwrap();
    fixture
        .engine
        .resolver
        .set_generation(2, 2, Some(Arc::clone(&fixture.engine.hydration)), None)
        .unwrap();
    fixture
        .engine
        .classify_unknown_base_node(&old_view, "file.txt", old_node)
        .unwrap();
    assert_eq!(snapshot.get_node(2, "file.txt").unwrap().unwrap().size, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_git_blob_and_symlink_reads_recheck_the_captured_claim() {
    use crab_coordination::{
        read_retention::{ReadRetentionLease, RetainedReadRoot},
        read_retention_runtime::ReadRetentionSession,
    };

    let bytes = Bytes::from_static(b"target.txt");
    let (root, git_dir, oid) = create_git_repo_with_blob(&bytes);
    let nodes = vec![
        BaseNode {
            path: "ordinary.txt".into(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: Some(oid.clone()),
            pointer: None,
            size: bytes.len() as u64,
        },
        BaseNode {
            path: "link".into(),
            node_type: NodeType::Symlink,
            mode: 0o120_000,
            object_oid: Some(oid.clone()),
            pointer: None,
            size: bytes.len() as u64,
        },
    ];
    let mut fixture = test_engine_with_nodes(nodes);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader =
        Some(Arc::new(OdbReader::new(&git_dir).unwrap()));

    let stored = crate::test_support::StoredPointer::new(
        &root.path().join("native"),
        Bytes::from_static(b"native capture"),
    )
    .await;
    let layout = &stored.context.store_layout;
    let claim = ReadRetentionLease::create(
        layout.store().inner().clone(),
        layout.read_retention_claim_path("fixture"),
        RetainedReadRoot::new("a".repeat(64), 1).unwrap(),
    )
    .await
    .unwrap();
    let retention = ReadRetentionSession::default();
    let hydrator = stored
        .context
        .hydrator
        .as_ref()
        .clone()
        .with_read_retention(retention.capture().unwrap().retain(claim).unwrap());
    let hydration = fixture
        .engine
        .hydration
        .for_reader(Arc::new(crab_read::PointerReader::new(
            Some(Arc::new(hydrator)),
            None,
            None,
        )));
    let engine = &fixture.engine;
    engine
        .resolver
        .set_generation(1, 0, Some(hydration), None)
        .unwrap();
    let view = engine.resolver.capture_view();
    let lease = engine.open_read("ordinary.txt").unwrap();
    assert_eq!(engine.read_at(&lease, 0, 1024).await.unwrap(), bytes);
    assert_eq!(
        engine
            .read_captured_symlink_target(&view, &oid)
            .await
            .unwrap(),
        "target.txt"
    );

    retention.shutdown().await.unwrap();
    assert!(matches!(
        engine.read_at(&lease, 0, 1024).await,
        Err(CrabError::Read(crab_read::ReadError::Retention(_)))
    ));
    assert!(matches!(
        engine.read_captured_symlink_target(&view, &oid).await,
        Err(CrabError::Read(crab_read::ReadError::Retention(_)))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn odb_promotion_uses_verified_bytes_through_copy_completion() {
    let (root, git_dir, oid) = create_git_repo_with_blob(b"abcdefghij");
    let cache = root.path().join("blob_cache");
    let reader = OdbReader::new(&git_dir).unwrap();
    reader.read_blob(&oid).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join(&oid), b"XXXXXXXXXX").unwrap();
    let mut fixture = test_engine_with_nodes(vec![BaseNode {
        path: "file.txt".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some(oid),
        pointer: None,
        size: 10,
    }]);
    Arc::get_mut(&mut fixture.engine).unwrap().odb_reader = Some(Arc::new(reader));
    fixture.engine.write("file.txt", 3, b"!").await.unwrap();
    assert_eq!(
        fixture
            .engine
            .read("file.txt", 0, 20)
            .await
            .unwrap()
            .as_ref(),
        b"abc!efghij"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_pointer_promotion_discards_output_before_retry() {
    struct Gate {
        first: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl crab_read::XorbAvailability for Gate {
        async fn ensure_available(
            &self,
            _path: &object_store::path::Path,
        ) -> crab_read::Result<()> {
            if self.first.swap(false, Ordering::AcqRel) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &root.path().join("shared"),
        Bytes::from_static(b"remote pointer bytes"),
    )
    .await;
    let gate = Arc::new(Gate {
        first: std::sync::atomic::AtomicBool::new(true),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let hydrator = stored
        .context
        .hydrator
        .as_ref()
        .clone()
        .with_availability(gate.clone());
    let hydration = crate::pipeline::create_hydration(
        Arc::new(crate::ChunkCache::open(root.path().join("chunks"), None).unwrap()),
        Arc::new(VerifiedSet::default()),
        CancellationToken::new(),
        Some(stored.context.store_layout),
        Some(Arc::new(hydrator)),
        None,
        None,
    )
    .unwrap();
    let mut fixture = test_engine_with_nodes(vec![BaseNode {
        path: "file.bin".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: None,
        pointer: Some(crate::blob::FilePointer::Crab(stored.pointer.clone())),
        size: stored.pointer.size,
    }]);
    fixture
        .engine
        .resolver
        .set_generation(1, 0, Some(Arc::clone(&hydration)), None)
        .unwrap();
    Arc::get_mut(&mut fixture.engine).unwrap().hydration = hydration;
    let active = Arc::clone(&fixture.engine);
    let write = tokio::spawn(async move { active.write("file.bin", 0, b"R").await });
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    write.abort();
    let _ = write.await;
    let final_path = fixture.overlay.backing_path_for("file.bin");
    assert!(
        std::fs::read_dir(final_path.parent().unwrap())
            .unwrap()
            .next()
            .is_none()
    );
    // Let any abandoned source future finish while a new promotion starts.
    gate.release.notify_one();
    fixture.engine.write("file.bin", 0, b"R").await.unwrap();
    assert_eq!(
        fixture
            .engine
            .read("file.bin", 0, 100)
            .await
            .unwrap()
            .as_ref(),
        b"Remote pointer bytes"
    );
    fixture.engine.shutdown_background().await;
}
