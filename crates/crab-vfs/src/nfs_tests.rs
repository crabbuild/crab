use super::*;
use crate::ChunkCache;
use crate::data_plane::{NoopFileIndexResolver, NoopShardLoader, NoopXorbFetcher};
use crate::engine::{BaseRenameEntry, OverlayWriter};
use crate::hydration::HydrationService;
use crate::overlay::OverlayStore;
use crate::resolver::{OverlayEntry, OverlayLookup};
use crate::snapshot::{BaseNode, SnapshotStore};
use crate::verified_set::VerifiedSet;
use tokio_util::sync::CancellationToken;

struct JournalSyncFixture {
    fs: CrabNfsFs,
    engine: Arc<VfsEngine>,
    overlay: Arc<SyncOnlyOverlay>,
    _root: tempfile::TempDir,
    _cache: tempfile::TempDir,
}

struct NfsReadFixture {
    fs: CrabNfsFs,
    engine: Arc<VfsEngine>,
    _root: tempfile::TempDir,
    _cache: tempfile::TempDir,
}

struct SyncOnlyOverlay {
    fail_path: Option<String>,
    synced_paths: Mutex<Vec<String>>,
    checkpoints: AtomicU64,
}

impl SyncOnlyOverlay {
    fn new(fail_path: Option<&str>) -> Self {
        Self {
            fail_path: fail_path.map(str::to_owned),
            synced_paths: Mutex::new(Vec::new()),
            checkpoints: AtomicU64::new(0),
        }
    }

    fn synced_paths(&self) -> Vec<String> {
        self.synced_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::SeqCst)
    }
}

impl OverlayWriter for SyncOnlyOverlay {
    fn get(&self, _path: &str) -> Option<OverlayEntry> {
        None
    }

    fn get_backing_path(&self, _path: &str) -> Option<PathBuf> {
        None
    }

    fn create_file(&self, path: &str, _mode: u32) -> crate::core::error::Result<OverlayEntry> {
        Err(CrabError::Internal(format!(
            "test overlay cannot create {path}"
        )))
    }

    fn write_file(
        &self,
        path: &str,
        _offset: u64,
        _data: &[u8],
    ) -> crate::core::error::Result<usize> {
        Err(CrabError::Internal(format!(
            "test overlay cannot write {path}"
        )))
    }

    fn promote(
        &self,
        path: &str,
        _mode: u32,
        _content: &[u8],
        _source_oid: Option<&str>,
    ) -> crate::core::error::Result<OverlayEntry> {
        Err(CrabError::Internal(format!(
            "test overlay cannot promote {path}"
        )))
    }

    fn remove(&self, path: &str) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot remove {path}"
        )))
    }

    fn rename(&self, old_path: &str, new_path: &str) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot rename {old_path} to {new_path}"
        )))
    }

    fn rename_base_subtree(&self, _entries: &[BaseRenameEntry]) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(
            "test overlay cannot rename base subtree".into(),
        ))
    }

    fn mkdir(&self, path: &str, _mode: u32) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot mkdir {path}"
        )))
    }

    fn rmdir(&self, path: &str) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot rmdir {path}"
        )))
    }

    fn set_mtime(&self, path: &str, _mtime_ns: i64) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot set mtime for {path}"
        )))
    }

    fn set_mode(&self, path: &str, _mode: u32) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(format!(
            "test overlay cannot set mode for {path}"
        )))
    }

    fn mutate_content(
        &self,
        _path: Option<&str>,
        _file: &std::fs::File,
        _mtime_ns: i64,
        _mutation: &mut dyn FnMut(&std::fs::File) -> crate::Result<()>,
    ) -> crate::core::error::Result<()> {
        Err(CrabError::Internal(
            "test overlay cannot mutate content".into(),
        ))
    }

    fn promote_from_file(
        &self,
        path: &str,
        _mode: u32,
        _size: u64,
        _source_oid: Option<&str>,
    ) -> crate::core::error::Result<OverlayEntry> {
        Err(CrabError::Internal(format!(
            "test overlay cannot promote from file {path}"
        )))
    }

    fn backing_path_for(&self, path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn create_symlink(
        &self,
        path: &str,
        _target: &str,
        _mode: u32,
    ) -> crate::core::error::Result<OverlayEntry> {
        Err(CrabError::Internal(format!(
            "test overlay cannot symlink {path}"
        )))
    }

    fn sync_path(&self, path: &str) -> crate::core::error::Result<()> {
        self.synced_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(path.to_owned());
        if self.fail_path.as_deref() == Some(path) {
            return Err(CrabError::Internal(format!("sync failed for {path}")));
        }
        Ok(())
    }

    fn checkpoint(&self) -> crate::core::error::Result<()> {
        self.checkpoints.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn test_hydration(cache: &tempfile::TempDir) -> Arc<HydrationService> {
    HydrationService::new(
        Arc::new(ChunkCache::open(cache.path().join("chunks"), Some(1024 * 1024)).unwrap()),
        Arc::new(VerifiedSet::new(16)),
        Arc::new(NoopFileIndexResolver),
        Arc::new(NoopShardLoader),
        Arc::new(NoopXorbFetcher),
        None,
        Some(1),
        CancellationToken::new(),
    )
}

fn journal_sync_fixture(fail_path: Option<&str>) -> JournalSyncFixture {
    let root = tempfile::tempdir().unwrap();
    let snapshot =
        Arc::new(SnapshotStore::open_or_create(&root.path().join("snapshot.sqlite")).unwrap());
    let resolver =
        Arc::new(FuseResolver::new(Arc::clone(&snapshot), None, 0, 0, None, None).unwrap());
    let cache = tempfile::tempdir().unwrap();
    let hydration = test_hydration(&cache);
    let overlay = Arc::new(SyncOnlyOverlay::new(fail_path));
    let overlay_writer: Arc<dyn OverlayWriter> = overlay.clone();
    let engine = Arc::new(VfsEngine::new(
        Arc::clone(&resolver),
        Some(overlay_writer),
        hydration,
        None,
        Some(snapshot),
    ));
    let fs = CrabNfsFs::new(resolver, Arc::clone(&engine), ".git", false, None);

    JournalSyncFixture {
        fs,
        engine,
        overlay,
        _root: root,
        _cache: cache,
    }
}

fn nfs_read_fixture(nodes: Vec<BaseNode>) -> NfsReadFixture {
    let root = tempfile::tempdir().unwrap();
    let snapshot =
        Arc::new(SnapshotStore::open_or_create(&root.path().join("snapshot.sqlite")).unwrap());
    snapshot
        .publish_generation("abc123", "refs/heads/main", &nodes)
        .unwrap();
    let overlay_store = Arc::new(
        OverlayStore::open(&root.path().join("overlay.db"), &root.path().join("upper")).unwrap(),
    );
    let overlay_lookup: Arc<dyn OverlayLookup> = overlay_store.clone();
    let overlay_writer: Arc<dyn OverlayWriter> = overlay_store;
    let cache = tempfile::tempdir().unwrap();
    let hydration = test_hydration(&cache);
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
        Arc::clone(&resolver),
        Some(overlay_writer),
        hydration,
        None,
        Some(snapshot),
    ));
    let fs = CrabNfsFs::new(resolver, Arc::clone(&engine), ".git", false, None);

    NfsReadFixture {
        fs,
        engine,
        _root: root,
        _cache: cache,
    }
}

fn base_file(path: &str) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: None,
        pointer: None,
        size: 0,
    }
}

fn base_dir(path: &str) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::Dir,
        mode: 0o040_755,
        object_oid: None,
        pointer: None,
        size: 0,
    }
}

#[test]
fn id_table_renames_subtree_without_changing_ids() {
    let table = NfsIdTable::new(None);
    let dir = table.id_for_path("a", NodeType::Dir).unwrap();
    let file = table.id_for_path("a/file", NodeType::File).unwrap();

    table.rename_path("a", "b").unwrap();

    assert_eq!(table.path(dir).unwrap(), "b");
    assert_eq!(table.path(file).unwrap(), "b/file");
    assert_eq!(table.id_for_path("b/file", NodeType::File).unwrap(), file);
}

#[test]
fn id_table_rename_drops_replaced_subtree_ids() {
    let table = NfsIdTable::new(None);
    let moved_file = table.id_for_path("src/file", NodeType::File).unwrap();
    let replaced = table.id_for_path("dst", NodeType::Dir).unwrap();
    let replaced_child = table.id_for_path("dst/stale", NodeType::File).unwrap();

    let renamed = table.rename_path("src", "dst").unwrap();

    assert_eq!(table.path(moved_file).unwrap(), "dst/file");
    assert_eq!(table.path(replaced), Err(nfsstat3::NFS3ERR_STALE));
    assert_eq!(table.path(replaced_child), Err(nfsstat3::NFS3ERR_STALE));
    assert_eq!(renamed.moved, vec![moved_file]);
    assert_eq!(renamed.replaced, vec![replaced, replaced_child]);
    assert_eq!(
        table.id_for_path("dst/file", NodeType::File).unwrap(),
        moved_file
    );
}

#[test]
fn id_table_remove_reports_removed_subtree_ids() {
    let table = NfsIdTable::new(None);
    let dir = table.id_for_path("dir", NodeType::Dir).unwrap();
    let file = table.id_for_path("dir/file", NodeType::File).unwrap();
    let other = table.id_for_path("other", NodeType::File).unwrap();

    let removed = table.remove_path("dir").unwrap();

    assert_eq!(removed, vec![dir, file]);
    assert_eq!(table.path(dir), Err(nfsstat3::NFS3ERR_STALE));
    assert_eq!(table.path(file), Err(nfsstat3::NFS3ERR_STALE));
    assert_eq!(table.path(other).unwrap(), "other");
}

#[test]
fn id_table_moves_and_removes_exclusive_verifiers() {
    let table = NfsIdTable::new(None);
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);

    table.record_exclusive_create("src/file", verifier).unwrap();
    table.rename_path("src", "dst").unwrap();

    assert_eq!(table.exclusive_verifier("src/file").unwrap(), None);
    assert_eq!(
        table.exclusive_verifier("dst/file").unwrap(),
        Some(verifier)
    );

    table.remove_path("dst").unwrap();

    assert_eq!(table.exclusive_verifier("dst/file").unwrap(), None);
}

#[test]
fn id_table_persists_exclusive_create_verifiers() {
    let dir = tempfile::tempdir().unwrap();
    let verifier_path = dir.path().join("nfs-exclusive-verifiers.json");
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);

    {
        let table = NfsIdTable::new(Some(verifier_path.clone()));
        table.record_exclusive_create("src/file", verifier).unwrap();
        table.rename_path("src", "dst").unwrap();
    }

    let reopened = NfsIdTable::new(Some(verifier_path));

    assert_eq!(reopened.exclusive_verifier("src/file").unwrap(), None);
    assert_eq!(
        reopened.exclusive_verifier("dst/file").unwrap(),
        Some(verifier)
    );
}

#[test]
fn id_table_record_exclusive_create_preserves_state_when_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let verifier_path = store_dir.join("nfs-exclusive-verifiers.json");
    let first = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);
    let second = nfs::createverf3([8, 7, 6, 5, 4, 3, 2, 1]);
    let table = NfsIdTable::new(Some(verifier_path));
    table.record_exclusive_create("existing", first).unwrap();

    std::fs::remove_dir_all(&store_dir).unwrap();
    std::fs::write(&store_dir, b"not a directory").unwrap();

    assert_eq!(
        table.record_exclusive_create("new", second),
        Err(nfsstat3::NFS3ERR_IO)
    );
    assert_eq!(
        table.record_exclusive_create("existing", second),
        Err(nfsstat3::NFS3ERR_IO)
    );
    assert_eq!(table.exclusive_verifier("new").unwrap(), None);
    assert_eq!(table.exclusive_verifier("existing").unwrap(), Some(first));
}

#[test]
fn id_table_remove_exclusive_verifier_preserves_state_when_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let verifier_path = store_dir.join("nfs-exclusive-verifiers.json");
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);
    let table = NfsIdTable::new(Some(verifier_path));
    table.record_exclusive_create("pending", verifier).unwrap();

    std::fs::remove_dir_all(&store_dir).unwrap();
    std::fs::write(&store_dir, b"not a directory").unwrap();

    assert_eq!(
        table.remove_exclusive_verifier("pending"),
        Err(nfsstat3::NFS3ERR_IO)
    );
    assert_eq!(table.exclusive_verifier("pending").unwrap(), Some(verifier));
}

#[test]
fn id_table_remove_preserves_state_when_verifier_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let verifier_path = store_dir.join("nfs-exclusive-verifiers.json");
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);
    let table = NfsIdTable::new(Some(verifier_path));
    let dir_id = table.id_for_path("dir", NodeType::Dir).unwrap();
    let file_id = table.id_for_path("dir/file", NodeType::File).unwrap();
    table.record_exclusive_create("dir/file", verifier).unwrap();

    std::fs::remove_dir_all(&store_dir).unwrap();
    std::fs::write(&store_dir, b"not a directory").unwrap();

    assert_eq!(table.remove_path("dir"), Err(nfsstat3::NFS3ERR_IO));
    assert_eq!(table.path(dir_id).unwrap(), "dir");
    assert_eq!(table.path(file_id).unwrap(), "dir/file");
    assert_eq!(
        table.exclusive_verifier("dir/file").unwrap(),
        Some(verifier)
    );
}

#[test]
fn id_table_rename_preserves_state_when_verifier_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let verifier_path = store_dir.join("nfs-exclusive-verifiers.json");
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);
    let table = NfsIdTable::new(Some(verifier_path));
    let src_id = table.id_for_path("src", NodeType::Dir).unwrap();
    let file_id = table.id_for_path("src/file", NodeType::File).unwrap();
    let dst_id = table.id_for_path("dst/stale", NodeType::File).unwrap();
    table.record_exclusive_create("src/file", verifier).unwrap();

    std::fs::remove_dir_all(&store_dir).unwrap();
    std::fs::write(&store_dir, b"not a directory").unwrap();

    assert!(matches!(
        table.rename_path("src", "dst"),
        Err(nfsstat3::NFS3ERR_IO)
    ));
    assert_eq!(table.path(src_id).unwrap(), "src");
    assert_eq!(table.path(file_id).unwrap(), "src/file");
    assert_eq!(table.path(dst_id).unwrap(), "dst/stale");
    assert_eq!(
        table.exclusive_verifier("src/file").unwrap(),
        Some(verifier)
    );
    assert_eq!(table.exclusive_verifier("dst/file").unwrap(), None);
}

#[test]
fn exclusive_verifier_hex_round_trips() {
    let verifier = nfs::createverf3([0, 1, 2, 15, 16, 127, 128, 255]);
    let encoded = verifier_to_hex(verifier);

    assert_eq!(encoded, "0001020f107f80ff");
    assert_eq!(verifier_from_hex(&encoded), Some(verifier));
    assert_eq!(verifier_from_hex("not-hex"), None);
}

#[test]
fn nfs_name_rejects_slashes_and_non_utf8() {
    assert!(nfs_name(&filename3::from(b"file".as_slice())).is_ok());
    assert_eq!(
        nfs_name(&filename3::from(b"a/b".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        nfs_name(&filename3::from(vec![0xff])),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
}

#[test]
fn nfs_name_rejects_nul_and_oversized_components() {
    let max_name = filename3::from(vec![b'a'; NFS_MAX_COMPONENT_BYTES]);
    let too_long = filename3::from(vec![b'a'; NFS_MAX_COMPONENT_BYTES + 1]);

    assert_eq!(nfs_name(&max_name).unwrap().len(), NFS_MAX_COMPONENT_BYTES);
    assert_eq!(
        nfs_name(&filename3::from(b"a\0b".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(nfs_name(&too_long), Err(nfsstat3::NFS3ERR_NAMETOOLONG));
}

#[test]
fn nfs_child_name_rejects_dot_entries() {
    assert!(nfs_child_name(&filename3::from(b"file".as_slice())).is_ok());
    assert_eq!(
        nfs_child_name(&filename3::from(b".".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        nfs_child_name(&filename3::from(b"..".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
}

#[test]
fn nfs_symlink_target_rejects_empty_nul_non_utf8_and_oversized_paths() {
    let max_target = nfspath3::from(vec![b'a'; NFS_MAX_PATH_BYTES]);
    let too_long = nfspath3::from(vec![b'a'; NFS_MAX_PATH_BYTES + 1]);

    assert_eq!(
        nfs_symlink_target(&nfspath3::from(b"target.bin".as_slice())).unwrap(),
        "target.bin"
    );
    assert_eq!(
        nfs_symlink_target(&max_target).unwrap().len(),
        NFS_MAX_PATH_BYTES
    );
    assert_eq!(
        nfs_symlink_target(&nfspath3::from(b"".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        nfs_symlink_target(&nfspath3::from(b"a\0b".as_slice())),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        nfs_symlink_target(&nfspath3::from(vec![0xff])),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        nfs_symlink_target(&too_long),
        Err(nfsstat3::NFS3ERR_NAMETOOLONG)
    );
}

#[test]
fn synthetic_gitfile_is_not_a_mutable_child() {
    assert_eq!(
        ensure_mutable_child(ROOT_ID, ".git"),
        Err(nfsstat3::NFS3ERR_ROFS)
    );
    assert_eq!(ensure_mutable_child(ROOT_ID, "file"), Ok(()));
    assert_eq!(ensure_mutable_child(FIRST_DYNAMIC_ID, ".git"), Ok(()));
}

#[test]
fn path_absence_check_propagates_resolver_errors() {
    assert_eq!(
        ensure_path_absent(Err(CrabError::NotFound { path: "x".into() })),
        Ok(())
    );
    assert_eq!(
        ensure_path_absent(Err(CrabError::Internal("boom".into()))),
        Err(nfsstat3::NFS3ERR_IO)
    );
}

#[test]
fn nfs_read_rejects_non_regular_nodes() {
    assert_eq!(ensure_regular_file_for_read(NodeType::File), Ok(()));
    assert_eq!(
        ensure_regular_file_for_read(NodeType::Dir),
        Err(nfsstat3::NFS3ERR_ISDIR)
    );
    assert_eq!(
        ensure_regular_file_for_read(NodeType::Symlink),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
}

#[test]
fn nfs_write_rejects_non_regular_nodes_with_protocol_inval() {
    assert_eq!(ensure_regular_file_for_write(NodeType::File), Ok(()));
    assert_eq!(
        ensure_regular_file_for_write(NodeType::Dir),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        ensure_regular_file_for_write(NodeType::Symlink),
        Err(nfsstat3::NFS3ERR_INVAL)
    );
}

#[test]
fn nfs_setattr_size_requires_regular_file() {
    let attr = sattr3 {
        size: nfs::set_size3::Some(10),
        ..sattr3::default()
    };

    assert_eq!(validate_setattr_target(NodeType::File, &attr), Ok(()));
    assert_eq!(
        validate_setattr_target(NodeType::Dir, &attr),
        Err(nfsstat3::NFS3ERR_ISDIR)
    );
    assert_eq!(
        validate_setattr_target(NodeType::Symlink, &attr),
        Err(nfsstat3::NFS3ERR_ISDIR)
    );
}

#[test]
fn nfs_setattr_metadata_allows_non_regular_nodes() {
    let attr = sattr3 {
        mode: nfs::set_mode3::Some(0o755),
        ..sattr3::default()
    };

    assert_eq!(validate_setattr_target(NodeType::Dir, &attr), Ok(()));
    assert_eq!(validate_setattr_target(NodeType::Symlink, &attr), Ok(()));
}

#[test]
fn nfs_setattr_accepts_atime_changes_as_noatime() {
    let mut attr = sattr3::default();
    assert_eq!(ensure_setattr_supported(&attr), Ok(()));

    attr.atime = nfs::set_atime::SET_TO_SERVER_TIME;
    assert_eq!(ensure_setattr_supported(&attr), Ok(()));

    attr.atime = nfs::set_atime::SET_TO_CLIENT_TIME(nfstime3 {
        seconds: 1,
        nseconds: 0,
    });
    assert_eq!(ensure_setattr_supported(&attr), Ok(()));
}

#[test]
fn nfs_prefetch_paths_include_regular_files_only() {
    assert_eq!(
        file_prefetch_path(Some("model.bin"), NodeType::File),
        Some("model.bin".to_owned())
    );
    assert_eq!(
        file_prefetch_path(Some("models/weights.bin"), NodeType::File),
        Some("models/weights.bin".to_owned())
    );
    assert_eq!(file_prefetch_path(None, NodeType::File), None);
    assert_eq!(file_prefetch_path(Some("models/dir"), NodeType::Dir), None);
    assert_eq!(
        file_prefetch_path(Some("models/link"), NodeType::Symlink),
        None
    );
}

#[test]
fn nfs_read_eof_detects_exact_boundary_for_known_size() {
    assert!(read_reached_eof(0, 10, 10, Some(10)));
    assert!(read_reached_eof(5, 5, 5, Some(10)));
    assert!(!read_reached_eof(0, 10, 10, Some(11)));
}

#[test]
fn nfs_read_eof_uses_short_read_for_unknown_size() {
    assert!(read_reached_eof(0, 3, 4, None));
    assert!(!read_reached_eof(0, 4, 4, None));
}

#[test]
fn readdirplus_cursor_resumes_from_cookie_path() {
    let ids = NfsIdTable::new(None);
    let file_id = ids.id_for_path("models/b.bin", NodeType::File).unwrap();

    assert_eq!(
        readdirplus_cursor(&ids, ROOT_ID, "", 0),
        (None, true, false)
    );
    assert_eq!(
        readdirplus_cursor(&ids, ROOT_ID, "", GITFILE_ID),
        (None, false, false)
    );
    assert_eq!(
        readdirplus_cursor(&ids, ROOT_ID, "", file_id),
        (None, true, true)
    );
    assert_eq!(
        readdirplus_cursor(&ids, 99, "models", file_id),
        (Some("b.bin".to_owned()), false, false)
    );
}

#[test]
fn nfs_protocol_stats_snapshot_reports_read_and_directory_pressure() {
    let stats = NfsProtocolStats::new();

    stats.record_read_request(1024);
    stats.record_read_response(512);
    stats.record_read_request(65_536);
    stats.record_read_response(65_536);
    stats.record_read_request(1_048_576);
    stats.record_read_response(1_048_576);
    stats.record_read_request(1_048_577);
    stats.record_read_response(1_048_577);
    stats.record_readdirplus_request(1, false);
    stats.record_readdirplus_page(5, 1, true);
    stats.record_readdirplus_entry(true);
    stats.record_readdirplus_entry(true);
    stats.record_readdirplus_request(1, true);
    stats.record_readdirplus_page(NFS_LARGE_READDIRPLUS_ENTRY_THRESHOLD, 2, false);
    for _ in 0..4 {
        stats.record_readdirplus_entry(true);
    }
    stats.record_large_readdirplus();

    let snapshot = stats.snapshot();

    assert_eq!(snapshot.read_rpcs, 4);
    assert_eq!(snapshot.read_requested_bytes, 2_163_713);
    assert_eq!(snapshot.read_returned_bytes, 2_163_201);
    assert_eq!(snapshot.read_size_le_4k, 1);
    assert_eq!(snapshot.read_size_le_64k, 1);
    assert_eq!(snapshot.read_size_le_1m, 1);
    assert_eq!(snapshot.read_size_gt_1m, 1);
    assert_eq!(snapshot.readdirplus_rpcs, 2);
    assert_eq!(snapshot.readdirplus_entries, 6);
    assert_eq!(
        snapshot.readdirplus_materialized_entries,
        5 + NFS_LARGE_READDIRPLUS_ENTRY_THRESHOLD as u64
    );
    assert_eq!(snapshot.readdirplus_returned_candidates, 6);
    assert_eq!(snapshot.readdirplus_attr_resolutions, 6);
    assert_eq!(snapshot.readdirplus_prefetch_paths, 3);
    assert_eq!(snapshot.readdirplus_cookie_resumes, 2);
    assert_eq!(snapshot.readdirplus_cookie_misses, 1);
    assert_eq!(snapshot.readdirplus_skipped_entries, 0);
    assert_eq!(snapshot.readdirplus_large_dirs, 1);
    assert_eq!(snapshot.readdirplus_prefetch_errors, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_fsinfo_reports_crab_metadata_precision() {
    let fixture = nfs_read_fixture(Vec::new());

    let fsinfo =
        <CrabNfsFs as NfsReadFileSystem>::fsinfo(&fixture.fs, &FileHandleU64::new(ROOT_ID))
            .await
            .unwrap();

    assert!(matches!(fsinfo.obj_attributes, nfs::post_op_attr::Some(_)));
    assert_eq!(fsinfo.rtmax, NFS_TRANSFER_MAX_BYTES);
    assert_eq!(fsinfo.wtmax, NFS_TRANSFER_MAX_BYTES);
    assert_eq!(fsinfo.maxfilesize, NFS_MAX_FILE_SIZE_BYTES);
    assert_eq!(
        fsinfo.time_delta,
        nfstime3 {
            seconds: 1,
            nseconds: 0
        }
    );
    assert_eq!(fsinfo.properties & nfs::FSF3_SYMLINK, nfs::FSF3_SYMLINK);
    assert_eq!(
        fsinfo.properties & nfs::FSF3_HOMOGENEOUS,
        nfs::FSF3_HOMOGENEOUS
    );
    assert_eq!(fsinfo.properties & nfs::FSF3_CANSETTIME, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_getattr_reports_pointer_size_without_hydration() {
    let pointer = crab_types::pointer::Pointer {
        file_hash: [9; 32],
        size: 32 * 1024 * 1024,
        shard_hint: Some([4; 32]),
    };
    let fixture = nfs_read_fixture(vec![
        base_dir("models"),
        BaseNode {
            path: "models/model.bin".to_owned(),
            node_type: NodeType::File,
            mode: 0o100_644,
            object_oid: Some("pointer-blob-oid".to_owned()),
            pointer: Some(crate::blob::FilePointer::Crab(pointer.clone())),
            size: pointer.size,
        },
    ]);
    let root = FileHandleU64::new(ROOT_ID);
    let models = <CrabNfsFs as NfsReadFileSystem>::lookup(
        &fixture.fs,
        &root,
        &filename3::from(b"models".as_slice()),
    )
    .await
    .unwrap();
    let model = <CrabNfsFs as NfsReadFileSystem>::lookup(
        &fixture.fs,
        &models,
        &filename3::from(b"model.bin".as_slice()),
    )
    .await
    .unwrap();

    let attr = <CrabNfsFs as NfsReadFileSystem>::getattr(&fixture.fs, &model)
        .await
        .unwrap();

    assert_eq!(attr.size, pointer.size);
    assert_eq!(
        fixture
            .engine
            .hydration_read_stats_snapshot()
            .read_range_requests,
        0
    );
    assert_eq!(fixture.fs.protocol_stats.snapshot().read_rpcs, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_readdirplus_reports_synthetic_gitfile_without_prefetch() {
    let fixture = nfs_read_fixture(Vec::new());
    let root = FileHandleU64::new(ROOT_ID);

    let mut iter = <CrabNfsFs as NfsReadFileSystem>::readdirplus(&fixture.fs, &root, 0)
        .await
        .unwrap();
    let entry = match iter.next().await {
        NextResult::Ok(entry) => entry,
        NextResult::Eof => panic!("root directory did not include synthetic .git entry"),
        NextResult::Err(error) => panic!("root readdirplus failed: {error:?}"),
    };

    assert_eq!(entry.fileid, GITFILE_ID);
    assert_eq!(entry.name.as_ref(), b".git");
    assert_eq!(entry.name_attributes.unwrap().type_, ftype3::NF3REG);
    assert!(matches!(iter.next().await, NextResult::Eof));
    let stats = fixture.fs.protocol_stats.snapshot();
    assert_eq!(stats.readdirplus_materialized_entries, 1);
    assert_eq!(stats.readdirplus_returned_candidates, 1);
    assert_eq!(stats.readdirplus_prefetch_paths, 0);
    assert_eq!(stats.readdirplus_prefetch_errors, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_readdirplus_pages_large_directories_without_truncation() {
    let nodes = (0..600)
        .map(|index| base_file(&format!("file-{index:04}.bin")))
        .collect();
    let fixture = nfs_read_fixture(nodes);
    let root = FileHandleU64::new(ROOT_ID);
    let mut iter = <CrabNfsFs as NfsReadFileSystem>::readdirplus(&fixture.fs, &root, 0)
        .await
        .unwrap();
    let mut names = Vec::new();

    loop {
        match iter.next().await {
            NextResult::Ok(entry) => {
                names.push(String::from_utf8(entry.name.as_ref().to_vec()).unwrap());
            }
            NextResult::Eof => break,
            NextResult::Err(error) => panic!("root readdirplus failed: {error:?}"),
        }
    }

    assert_eq!(names.len(), 601);
    assert_eq!(names.first().map(String::as_str), Some(".git"));
    assert_eq!(names.last().map(String::as_str), Some("file-0599.bin"));
    let stats = fixture.fs.protocol_stats.snapshot();
    assert_eq!(stats.readdirplus_materialized_entries, 601);
    assert_eq!(stats.readdirplus_returned_candidates, 601);
    assert_eq!(fixture.fs.directory_pages.snapshot().entries, 3);
}

#[tokio::test]
async fn nfs_readdirplus_omits_placeholder_size_for_unknown_git_blob() {
    let fixture = nfs_read_fixture(vec![BaseNode {
        path: "unknown.txt".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("0123456789012345678901234567890123456789".to_owned()),
        pointer: None,
        size: 0,
    }]);
    let root = FileHandleU64::new(ROOT_ID);
    let mut iter = <CrabNfsFs as NfsReadFileSystem>::readdirplus(&fixture.fs, &root, 0)
        .await
        .unwrap();
    let _git = iter.next().await;
    let file = match iter.next().await {
        NextResult::Ok(entry) => entry,
        NextResult::Eof => panic!("unknown file missing from root readdirplus"),
        NextResult::Err(error) => panic!("root readdirplus failed: {error:?}"),
    };

    assert_eq!(file.name.as_ref(), b"unknown.txt");
    assert!(file.name_attributes.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_readdirplus_rejects_synthetic_gitfile_as_notdir() {
    let fixture = nfs_read_fixture(Vec::new());
    let gitfile = FileHandleU64::new(GITFILE_ID);

    let Err(err) = <CrabNfsFs as NfsReadFileSystem>::readdirplus(&fixture.fs, &gitfile, 0).await
    else {
        panic!("READDIRPLUS on synthetic .git unexpectedly succeeded");
    };

    assert_eq!(err, nfsstat3::NFS3ERR_NOTDIR);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_readlink_rejects_synthetic_gitfile_as_not_symlink() {
    let fixture = nfs_read_fixture(Vec::new());
    let gitfile = FileHandleU64::new(GITFILE_ID);

    let err = <CrabNfsFs as NfsReadFileSystem>::readlink(&fixture.fs, &gitfile)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_INVAL);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_lookup_rejects_child_lookup_under_file_handle() {
    let fixture = nfs_read_fixture(vec![base_file("parent.bin")]);
    let parent_id = fixture
        .fs
        .ids
        .id_for_path("parent.bin", NodeType::File)
        .unwrap();
    let parent = FileHandleU64::new(parent_id);

    let child_err = <CrabNfsFs as NfsReadFileSystem>::lookup(
        &fixture.fs,
        &parent,
        &filename3::from(b"child.bin".as_slice()),
    )
    .await
    .unwrap_err();
    let dot_err = <CrabNfsFs as NfsReadFileSystem>::lookup(
        &fixture.fs,
        &parent,
        &filename3::from(b".".as_slice()),
    )
    .await
    .unwrap_err();

    assert_eq!(child_err, nfsstat3::NFS3ERR_NOTDIR);
    assert_eq!(dot_err, nfsstat3::NFS3ERR_NOTDIR);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_create_under_file_parent_does_not_mutate_overlay_or_journal() {
    let fixture = nfs_read_fixture(vec![base_file("parent.bin")]);
    let parent_id = fixture
        .fs
        .ids
        .id_for_path("parent.bin", NodeType::File)
        .unwrap();
    let parent = FileHandleU64::new(parent_id);
    let name = filename3::from(b"child.bin".as_slice());

    let err = <CrabNfsFs as NfsFileSystem>::create(&fixture.fs, &parent, &name, sattr3::default())
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NOTDIR);
    assert!(matches!(
        fixture.fs.resolver.resolve_path("parent.bin/child.bin"),
        Err(CrabError::NotFound { .. })
    ));
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_create_rejects_long_name_before_overlay_or_journal_mutation() {
    let fixture = journal_sync_fixture(None);
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(vec![b'a'; NFS_MAX_COMPONENT_BYTES + 1]);

    let err = <CrabNfsFs as NfsFileSystem>::create(&fixture.fs, &root, &name, sattr3::default())
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NAMETOOLONG);
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
    assert!(fixture.overlay.synced_paths().is_empty());
    assert_eq!(fixture.overlay.checkpoints(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_exclusive_create_under_file_parent_does_not_record_verifier() {
    let fixture = nfs_read_fixture(vec![base_file("parent.bin")]);
    let parent_id = fixture
        .fs
        .ids
        .id_for_path("parent.bin", NodeType::File)
        .unwrap();
    let parent = FileHandleU64::new(parent_id);
    let name = filename3::from(b"exclusive.bin".as_slice());
    let verifier = nfs::createverf3([1, 2, 3, 4, 5, 6, 7, 8]);

    let err = <CrabNfsFs as NfsFileSystem>::create_exclusive(&fixture.fs, &parent, &name, verifier)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NOTDIR);
    assert_eq!(
        fixture
            .fs
            .ids
            .exclusive_verifier("parent.bin/exclusive.bin")
            .unwrap(),
        None
    );
    assert!(matches!(
        fixture.fs.resolver.resolve_path("parent.bin/exclusive.bin"),
        Err(CrabError::NotFound { .. })
    ));
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_read_retries_stale_pooled_lease_once() {
    let fixture = nfs_read_fixture(vec![base_file("race.bin")]);
    let id = fixture
        .fs
        .ids
        .id_for_path("race.bin", NodeType::File)
        .unwrap();
    let stale_lease = fixture.engine.open_read("race.bin").unwrap();
    drop(fixture.fs.read_leases.insert_and_pin(id, stale_lease));

    fixture.engine.write("race.bin", 0, b"A").await.unwrap();

    let (data, eof) =
        <CrabNfsFs as NfsReadFileSystem>::read(&fixture.fs, &FileHandleU64::new(id), 0, 8)
            .await
            .unwrap();

    assert_eq!(&data, b"A");
    assert!(eof);
    let leases = fixture.fs.read_leases.snapshot();
    assert_eq!(leases.entries, 1);
    assert_eq!(leases.hits, 1);
    assert_eq!(leases.misses, 0);
    assert_eq!(leases.evictions, 1);
    assert_eq!(leases.stale_retries, 1);
    let metrics = fixture.engine.read_metrics_snapshot();
    assert_eq!(metrics.open_read_calls, 2);
    assert_eq!(metrics.read_at_calls, 2);
    assert_eq!(metrics.stale_overlay_view_rejections, 1);
    assert_eq!(metrics.returned_bytes, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_unstable_write_stays_pending_until_commit() {
    let fixture = nfs_read_fixture(vec![base_file("dirty.bin")]);
    let id = fixture
        .fs
        .ids
        .id_for_path("dirty.bin", NodeType::File)
        .unwrap();
    let handle = FileHandleU64::new(id);

    let (attr, committed) =
        <CrabNfsFs as NfsFileSystem>::write(&fixture.fs, &handle, 0, b"abc", stable_how::UNSTABLE)
            .await
            .unwrap();

    assert_eq!(committed, stable_how::UNSTABLE);
    assert_eq!(attr.size, 3);
    let pending = fixture.fs.write_journal.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, "dirty.bin");
    assert_eq!(pending[0].last_write_stability, NfsWriteStability::Unstable);
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);

    <CrabNfsFs as NfsFileSystem>::commit(&fixture.fs, &handle, 0, 3)
        .await
        .unwrap();

    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 0);
    assert_eq!(
        &fixture.engine.read("dirty.bin", 0, 8).await.unwrap()[..],
        b"abc"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_stable_write_syncs_and_clears_journal_before_reply() {
    let fixture = nfs_read_fixture(vec![base_file("stable.bin")]);
    let id = fixture
        .fs
        .ids
        .id_for_path("stable.bin", NodeType::File)
        .unwrap();
    let handle = FileHandleU64::new(id);

    let (attr, committed) = <CrabNfsFs as NfsFileSystem>::write(
        &fixture.fs,
        &handle,
        0,
        b"synced",
        stable_how::DATA_SYNC,
    )
    .await
    .unwrap();

    assert_eq!(committed, stable_how::FILE_SYNC);
    assert_eq!(attr.size, 6);
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 0);
    assert_eq!(
        &fixture.engine.read("stable.bin", 0, 8).await.unwrap()[..],
        b"synced"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_commit_rejects_directory_handles_without_sync_attempt() {
    let fixture = nfs_read_fixture(vec![base_dir("dir")]);
    let root = FileHandleU64::new(ROOT_ID);
    let dir_id = fixture.fs.ids.id_for_path("dir", NodeType::Dir).unwrap();
    let dir = FileHandleU64::new(dir_id);

    let root_err = <CrabNfsFs as NfsFileSystem>::commit(&fixture.fs, &root, 0, 0)
        .await
        .unwrap_err();
    let dir_err = <CrabNfsFs as NfsFileSystem>::commit(&fixture.fs, &dir, 0, 0)
        .await
        .unwrap_err();

    assert_eq!(root_err, nfsstat3::NFS3ERR_INVAL);
    assert_eq!(dir_err, nfsstat3::NFS3ERR_INVAL);
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_commit_allows_synthetic_gitfile_without_sync_attempt() {
    let fixture = nfs_read_fixture(Vec::new());
    let gitfile = FileHandleU64::new(GITFILE_ID);

    <CrabNfsFs as NfsFileSystem>::commit(&fixture.fs, &gitfile, 0, 0)
        .await
        .unwrap();

    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_setattr_atime_is_a_noop_without_overlay_or_journal_mutation() {
    let fixture = nfs_read_fixture(vec![base_file("time.bin")]);
    let id = fixture
        .fs
        .ids
        .id_for_path("time.bin", NodeType::File)
        .unwrap();
    let attr = sattr3 {
        atime: nfs::set_atime::SET_TO_SERVER_TIME,
        ..sattr3::default()
    };

    <CrabNfsFs as NfsFileSystem>::setattr(&fixture.fs, &FileHandleU64::new(id), attr)
        .await
        .unwrap();

    assert!(matches!(
        fixture.fs.resolver.resolve_path("time.bin").unwrap(),
        ResolvedNode::Base(_)
    ));
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_create_syncs_new_file_once() {
    let fixture = nfs_read_fixture(Vec::new());
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"created.bin".as_slice());

    let (handle, attr) =
        <CrabNfsFs as NfsFileSystem>::create(&fixture.fs, &root, &name, sattr3::default())
            .await
            .unwrap();

    assert_eq!(attr.size, 0);
    assert_eq!(fixture.fs.ids.path(handle.as_u64()).unwrap(), "created.bin");
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 0);
    assert_eq!(
        fixture.engine.read("created.bin", 0, 1).await.unwrap(),
        Vec::<u8>::new()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_exclusive_create_syncs_and_clears_journal_before_reply() {
    let fixture = nfs_read_fixture(Vec::new());
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"exclusive.bin".as_slice());
    let verifier = nfs::createverf3([9, 8, 7, 6, 5, 4, 3, 2]);

    let handle =
        <CrabNfsFs as NfsFileSystem>::create_exclusive(&fixture.fs, &root, &name, verifier)
            .await
            .unwrap();

    assert_eq!(
        fixture.fs.ids.path(handle.as_u64()).unwrap(),
        "exclusive.bin"
    );
    assert_eq!(
        fixture.fs.ids.exclusive_verifier("exclusive.bin").unwrap(),
        Some(verifier)
    );
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_symlink_applies_mtime_and_syncs_once_before_reply() {
    let fixture = nfs_read_fixture(Vec::new());
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"link.bin".as_slice());
    let target = nfspath3::from(b"target.bin".as_slice());
    let mtime = nfstime3 {
        seconds: 1_700_000_000,
        nseconds: 0,
    };
    let attr = sattr3 {
        mtime: nfs::set_mtime::SET_TO_CLIENT_TIME(mtime),
        ..sattr3::default()
    };

    let (handle, returned_attr) =
        <CrabNfsFs as NfsFileSystem>::symlink(&fixture.fs, &root, &name, &target, &attr)
            .await
            .unwrap();

    assert_eq!(fixture.fs.ids.path(handle.as_u64()).unwrap(), "link.bin");
    assert_eq!(returned_attr.type_, ftype3::NF3LNK);
    assert_eq!(returned_attr.mtime, mtime);
    let readlink = <CrabNfsFs as NfsReadFileSystem>::readlink(&fixture.fs, &handle)
        .await
        .unwrap();
    assert_eq!(readlink.as_ref(), b"target.bin");
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_symlink_rejects_size_attr_before_overlay_create() {
    let fixture = nfs_read_fixture(Vec::new());
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"bad-link.bin".as_slice());
    let target = nfspath3::from(b"target.bin".as_slice());
    let attr = sattr3 {
        size: nfs::set_size3::Some(4),
        ..sattr3::default()
    };

    let err = <CrabNfsFs as NfsFileSystem>::symlink(&fixture.fs, &root, &name, &target, &attr)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_ISDIR);
    assert!(matches!(
        fixture.fs.resolver.resolve_path("bad-link.bin"),
        Err(CrabError::NotFound { .. })
    ));
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_symlink_rejects_long_target_before_overlay_or_journal_mutation() {
    let fixture = journal_sync_fixture(None);
    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"bad-link.bin".as_slice());
    let target = nfspath3::from(vec![b'a'; NFS_MAX_PATH_BYTES + 1]);

    let err = <CrabNfsFs as NfsFileSystem>::symlink(
        &fixture.fs,
        &root,
        &name,
        &target,
        &sattr3::default(),
    )
    .await
    .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NAMETOOLONG);
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert_eq!(fixture.fs.write_journal.snapshot().sync_attempts, 0);
    assert!(fixture.overlay.synced_paths().is_empty());
    assert_eq!(fixture.overlay.checkpoints(), 0);
}

#[test]
fn nfs_created_path_sync_failure_stays_pending() {
    let fixture = journal_sync_fixture(Some("created.bin"));

    let err = fixture.fs.sync_created_path("created.bin").unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_IO);
    assert_eq!(fixture.overlay.synced_paths(), vec!["created.bin"]);
    assert_eq!(fixture.overlay.checkpoints(), 0);
    let pending = fixture.fs.write_journal.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, "created.bin");
    assert_eq!(pending[0].last_write_stability, NfsWriteStability::FileSync);
    assert_eq!(pending[0].last_sync_error, Some(nfsstat3::NFS3ERR_IO));
    let snapshot = fixture.fs.write_journal.snapshot();
    assert_eq!(snapshot.pending_paths, 1);
    assert_eq!(snapshot.paths_with_sync_errors, 1);
    assert_eq!(snapshot.sync_attempts, 1);
    assert_eq!(snapshot.sync_successes, 0);
    assert_eq!(snapshot.sync_failures, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_remove_clears_derived_protocol_state_after_engine_mutation() {
    let fixture = nfs_read_fixture(vec![base_file("victim.bin")]);
    let id = fixture
        .fs
        .ids
        .id_for_path("victim.bin", NodeType::File)
        .unwrap();
    let handle = FileHandleU64::new(id);

    <CrabNfsFs as NfsFileSystem>::write(&fixture.fs, &handle, 0, b"dirty", stable_how::UNSTABLE)
        .await
        .unwrap();
    let lease = fixture.engine.open_read("victim.bin").unwrap();
    drop(fixture.fs.read_leases.insert_and_pin(id, lease));
    let root_page = fixture
        .fs
        .directory_pages
        .key("", fixture.fs.resolver.generation());
    fixture.fs.directory_pages.insert(
        root_page.clone(),
        Arc::new(vec![directory_candidate(id, "victim.bin")]),
    );

    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"victim.bin".as_slice());
    <CrabNfsFs as NfsFileSystem>::remove(&fixture.fs, &root, &name)
        .await
        .unwrap();

    assert_eq!(fixture.fs.ids.path(id), Err(nfsstat3::NFS3ERR_STALE));
    let leases = fixture.fs.read_leases.snapshot();
    assert_eq!(leases.entries, 0);
    assert_eq!(leases.evictions, 1);
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
    assert!(fixture.fs.directory_pages.get(&root_page).is_none());
    let directory_pages = fixture.fs.directory_pages.snapshot();
    assert_eq!(directory_pages.entries, 0);
    assert_eq!(directory_pages.stale_evictions, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_rename_moves_derived_protocol_state_after_engine_mutation() {
    let fixture = nfs_read_fixture(vec![
        base_dir("src"),
        base_file("src/file.bin"),
        base_dir("keep"),
    ]);
    let src_id = fixture.fs.ids.id_for_path("src", NodeType::Dir).unwrap();
    let file_id = fixture
        .fs
        .ids
        .id_for_path("src/file.bin", NodeType::File)
        .unwrap();
    let replaced_id = fixture
        .fs
        .ids
        .id_for_path("dst/stale.bin", NodeType::File)
        .unwrap();
    let lease = fixture.engine.open_read("src/file.bin").unwrap();
    drop(fixture.fs.read_leases.insert_and_pin(file_id, lease));
    fixture
        .fs
        .write_journal
        .mark_write("src/file.bin", NfsWriteStability::Unstable, 1);
    fixture
        .fs
        .write_journal
        .mark_write("dst/stale.bin", NfsWriteStability::Unstable, 2);
    let generation = fixture.fs.resolver.generation();
    let root_page = fixture.fs.directory_pages.key("", generation);
    let src_page = fixture.fs.directory_pages.key("src", generation);
    let dst_page = fixture.fs.directory_pages.key("dst", generation);
    let keep_page = fixture.fs.directory_pages.key("keep", generation);
    fixture.fs.directory_pages.insert(
        root_page.clone(),
        Arc::new(vec![directory_candidate(src_id, "src")]),
    );
    fixture.fs.directory_pages.insert(
        src_page.clone(),
        Arc::new(vec![directory_candidate(file_id, "file.bin")]),
    );
    fixture.fs.directory_pages.insert(
        dst_page.clone(),
        Arc::new(vec![directory_candidate(replaced_id, "stale.bin")]),
    );
    fixture.fs.directory_pages.insert(
        keep_page.clone(),
        Arc::new(vec![directory_candidate(99, "kept.bin")]),
    );

    let root = FileHandleU64::new(ROOT_ID);
    let src = filename3::from(b"src".as_slice());
    let dst = filename3::from(b"dst".as_slice());
    <CrabNfsFs as NfsFileSystem>::rename(&fixture.fs, &root, &src, &root, &dst)
        .await
        .unwrap();

    assert_eq!(fixture.fs.ids.path(src_id).unwrap(), "dst");
    assert_eq!(fixture.fs.ids.path(file_id).unwrap(), "dst/file.bin");
    assert_eq!(
        fixture.fs.ids.path(replaced_id),
        Err(nfsstat3::NFS3ERR_STALE)
    );
    let leases = fixture.fs.read_leases.snapshot();
    assert_eq!(leases.entries, 0);
    assert_eq!(leases.evictions, 1);
    assert_eq!(
        fixture
            .fs
            .write_journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.path, entry.overlay_version))
            .collect::<Vec<_>>(),
        vec![("dst/file.bin".to_owned(), 1)]
    );
    assert!(fixture.fs.directory_pages.get(&root_page).is_none());
    assert!(fixture.fs.directory_pages.get(&src_page).is_none());
    assert!(fixture.fs.directory_pages.get(&dst_page).is_none());
    assert!(fixture.fs.directory_pages.get(&keep_page).is_some());
    let directory_pages = fixture.fs.directory_pages.snapshot();
    assert_eq!(directory_pages.entries, 1);
    assert_eq!(directory_pages.stale_evictions, 3);
    assert_eq!(
        fixture.engine.read("dst/file.bin", 0, 1).await.unwrap(),
        Vec::<u8>::new()
    );
    assert!(matches!(
        fixture.engine.read("src/file.bin", 0, 1).await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_failed_remove_keeps_derived_protocol_state_unchanged() {
    let fixture = nfs_read_fixture(vec![base_dir("dir"), base_file("dir/file.bin")]);
    let dir_id = fixture.fs.ids.id_for_path("dir", NodeType::Dir).unwrap();
    let file_id = fixture
        .fs
        .ids
        .id_for_path("dir/file.bin", NodeType::File)
        .unwrap();
    let lease = fixture.engine.open_read("dir/file.bin").unwrap();
    drop(fixture.fs.read_leases.insert_and_pin(file_id, lease));
    fixture
        .fs
        .write_journal
        .mark_write("dir/file.bin", NfsWriteStability::Unstable, 1);
    let generation = fixture.fs.resolver.generation();
    let root_page = fixture.fs.directory_pages.key("", generation);
    let dir_page = fixture.fs.directory_pages.key("dir", generation);
    fixture.fs.directory_pages.insert(
        root_page.clone(),
        Arc::new(vec![directory_candidate(dir_id, "dir")]),
    );
    fixture.fs.directory_pages.insert(
        dir_page.clone(),
        Arc::new(vec![directory_candidate(file_id, "file.bin")]),
    );

    let root = FileHandleU64::new(ROOT_ID);
    let name = filename3::from(b"dir".as_slice());
    let err = <CrabNfsFs as NfsFileSystem>::remove(&fixture.fs, &root, &name)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NOTEMPTY);
    assert_eq!(fixture.fs.ids.path(dir_id).unwrap(), "dir");
    assert_eq!(fixture.fs.ids.path(file_id).unwrap(), "dir/file.bin");
    let leases = fixture.fs.read_leases.snapshot();
    assert_eq!(leases.entries, 1);
    assert_eq!(leases.evictions, 0);
    assert_eq!(
        fixture
            .fs
            .write_journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.path, entry.overlay_version))
            .collect::<Vec<_>>(),
        vec![("dir/file.bin".to_owned(), 1)]
    );
    assert!(fixture.fs.directory_pages.get(&root_page).is_some());
    assert!(fixture.fs.directory_pages.get(&dir_page).is_some());
    let directory_pages = fixture.fs.directory_pages.snapshot();
    assert_eq!(directory_pages.entries, 2);
    assert_eq!(directory_pages.evictions, 0);
    assert_eq!(directory_pages.stale_evictions, 0);
    assert!(fixture.fs.resolver.resolve_path("dir").is_ok());
    assert!(fixture.fs.resolver.resolve_path("dir/file.bin").is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_failed_rename_keeps_derived_protocol_state_unchanged() {
    let fixture = nfs_read_fixture(vec![base_dir("src"), base_file("src/file.bin")]);
    let src_id = fixture.fs.ids.id_for_path("src", NodeType::Dir).unwrap();
    let file_id = fixture
        .fs
        .ids
        .id_for_path("src/file.bin", NodeType::File)
        .unwrap();
    let lease = fixture.engine.open_read("src/file.bin").unwrap();
    drop(fixture.fs.read_leases.insert_and_pin(file_id, lease));
    fixture
        .fs
        .write_journal
        .mark_write("src/file.bin", NfsWriteStability::Unstable, 1);
    let generation = fixture.fs.resolver.generation();
    let root_page = fixture.fs.directory_pages.key("", generation);
    let src_page = fixture.fs.directory_pages.key("src", generation);
    fixture.fs.directory_pages.insert(
        root_page.clone(),
        Arc::new(vec![directory_candidate(src_id, "src")]),
    );
    fixture.fs.directory_pages.insert(
        src_page.clone(),
        Arc::new(vec![directory_candidate(file_id, "file.bin")]),
    );

    let root = FileHandleU64::new(ROOT_ID);
    let src_handle = FileHandleU64::new(src_id);
    let src = filename3::from(b"src".as_slice());
    let child = filename3::from(b"child".as_slice());
    let err = <CrabNfsFs as NfsFileSystem>::rename(&fixture.fs, &root, &src, &src_handle, &child)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_ROFS);
    assert_eq!(fixture.fs.ids.path(src_id).unwrap(), "src");
    assert_eq!(fixture.fs.ids.path(file_id).unwrap(), "src/file.bin");
    let leases = fixture.fs.read_leases.snapshot();
    assert_eq!(leases.entries, 1);
    assert_eq!(leases.evictions, 0);
    assert_eq!(
        fixture
            .fs
            .write_journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.path, entry.overlay_version))
            .collect::<Vec<_>>(),
        vec![("src/file.bin".to_owned(), 1)]
    );
    assert!(fixture.fs.directory_pages.get(&root_page).is_some());
    assert!(fixture.fs.directory_pages.get(&src_page).is_some());
    let directory_pages = fixture.fs.directory_pages.snapshot();
    assert_eq!(directory_pages.entries, 2);
    assert_eq!(directory_pages.evictions, 0);
    assert_eq!(directory_pages.stale_evictions, 0);
    assert!(fixture.fs.resolver.resolve_path("src").is_ok());
    assert!(fixture.fs.resolver.resolve_path("src/file.bin").is_ok());
    assert!(matches!(
        fixture.fs.resolver.resolve_path("src/child"),
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn nfs_rename_into_file_parent_keeps_source_unchanged() {
    let fixture = nfs_read_fixture(vec![base_file("src.bin"), base_file("parent.bin")]);
    let src_id = fixture
        .fs
        .ids
        .id_for_path("src.bin", NodeType::File)
        .unwrap();
    let parent_id = fixture
        .fs
        .ids
        .id_for_path("parent.bin", NodeType::File)
        .unwrap();
    let root = FileHandleU64::new(ROOT_ID);
    let parent = FileHandleU64::new(parent_id);
    let src = filename3::from(b"src.bin".as_slice());
    let child = filename3::from(b"child.bin".as_slice());

    let err = <CrabNfsFs as NfsFileSystem>::rename(&fixture.fs, &root, &src, &parent, &child)
        .await
        .unwrap_err();

    assert_eq!(err, nfsstat3::NFS3ERR_NOTDIR);
    assert_eq!(fixture.fs.ids.path(src_id).unwrap(), "src.bin");
    assert!(fixture.fs.resolver.resolve_path("src.bin").is_ok());
    assert!(matches!(
        fixture.fs.resolver.resolve_path("parent.bin/child.bin"),
        Err(CrabError::NotFound { .. })
    ));
    assert!(fixture.fs.write_journal.pending().unwrap().is_empty());
}

#[test]
fn nfs_directory_page_cache_tracks_hits_misses_and_stale_generation() {
    let cache = NfsDirectoryPageCache::new(4, 4096);
    let key = cache.key("models", 1);
    let next_generation = cache.key("models", 2);
    let candidates = Arc::new(vec![directory_candidate(10, "weights.bin")]);

    assert!(cache.get(&key).is_none());
    cache.insert(key.clone(), Arc::clone(&candidates));
    let hit = cache.get(&key).unwrap();
    assert_eq!(hit.len(), 1);
    assert!(Arc::ptr_eq(&hit, &candidates));
    assert!(cache.get(&next_generation).is_none());

    let snapshot = cache.snapshot();
    assert_eq!(snapshot.entries, 0);
    assert_eq!(snapshot.hits, 1);
    assert_eq!(snapshot.misses, 2);
    assert_eq!(snapshot.stale_evictions, 1);
}

#[test]
fn nfs_directory_page_cache_evicts_lru_entries() {
    let cache = NfsDirectoryPageCache::new(1, 4096);
    let first = cache.key("a", 1);
    let second = cache.key("b", 1);

    cache.insert(
        first.clone(),
        Arc::new(vec![directory_candidate(10, "a.bin")]),
    );
    assert!(cache.get(&first).is_some());
    cache.insert(
        second.clone(),
        Arc::new(vec![directory_candidate(20, "b.bin")]),
    );

    assert!(cache.get(&first).is_none());
    assert!(cache.get(&second).is_some());
    let snapshot = cache.snapshot();
    assert_eq!(snapshot.entries, 1);
    assert_eq!(snapshot.evictions, 1);
}

#[test]
fn nfs_directory_page_cache_keeps_unrelated_directory_after_path_invalidation() {
    let cache = NfsDirectoryPageCache::new(4, 4096);
    let mutated = cache.key("models", 1);
    let unrelated = cache.key("datasets", 1);

    cache.insert(
        mutated.clone(),
        Arc::new(vec![directory_candidate(10, "weights.bin")]),
    );
    cache.insert(
        unrelated.clone(),
        Arc::new(vec![directory_candidate(20, "sample.bin")]),
    );

    cache.invalidate_path("models");

    assert!(cache.get(&mutated).is_none());
    assert!(cache.get(&unrelated).is_some());
    let snapshot = cache.snapshot();
    assert_eq!(snapshot.entries, 1);
    assert_eq!(snapshot.stale_evictions, 1);
}

#[test]
fn nfs_directory_page_cache_invalidates_renamed_subtree_without_dropping_sibling() {
    let cache = NfsDirectoryPageCache::new(4, 4096);
    let root = cache.key("models", 1);
    let child = cache.key("models/checkpoints", 1);
    let sibling = cache.key("datasets", 1);

    cache.insert(
        root.clone(),
        Arc::new(vec![directory_candidate(10, "a.bin")]),
    );
    cache.insert(
        child.clone(),
        Arc::new(vec![directory_candidate(20, "b.bin")]),
    );
    cache.insert(
        sibling.clone(),
        Arc::new(vec![directory_candidate(30, "c.bin")]),
    );

    cache.invalidate_rename("models", "renamed-models");

    assert!(cache.get(&root).is_none());
    assert!(cache.get(&child).is_none());
    assert!(cache.get(&sibling).is_some());
    let snapshot = cache.snapshot();
    assert_eq!(snapshot.entries, 1);
    assert_eq!(snapshot.stale_evictions, 2);
}

#[test]
fn nfs_directory_page_cache_compacts_invalidation_versions_when_bounded() {
    let cache = NfsDirectoryPageCache::new(4, 4096);
    let key = cache.key("keep", 1);

    cache.insert(
        key.clone(),
        Arc::new(vec![directory_candidate(10, "keep.bin")]),
    );
    for index in 0..=NFS_DIRECTORY_PAGE_INVALIDATION_MAX_ENTRIES {
        cache.invalidate_path(&format!("dir-{index}"));
    }

    let refreshed = cache.key("keep", 1);
    assert!(cache.get(&key).is_none());
    assert!(cache.get(&refreshed).is_none());
    let snapshot = cache.snapshot();
    assert_eq!(snapshot.entries, 0);
    assert_eq!(snapshot.stale_evictions, 1);
}

fn directory_candidate(id: u64, name: &str) -> NfsDirectoryCandidate {
    NfsDirectoryCandidate {
        id,
        name: name.to_owned(),
        path: Some(name.to_owned()),
        node_type: NodeType::File,
        attr: None,
    }
}

#[test]
fn nfs_write_journal_tracks_stability_and_sync_errors() {
    let journal = NfsWriteJournal::new();

    journal.mark_write("z.bin", NfsWriteStability::Unstable, 7);
    journal.mark_write("a.bin", NfsWriteStability::DataSync, 8);
    journal.record_sync_error("a.bin", nfsstat3::NFS3ERR_IO);
    journal.mark_synced("z.bin");

    let pending = journal.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, "a.bin");
    assert_eq!(pending[0].overlay_version, 8);
    assert_eq!(pending[0].last_write_stability, NfsWriteStability::DataSync);
    assert_eq!(pending[0].last_sync_error, Some(nfsstat3::NFS3ERR_IO));
}

#[test]
fn nfs_write_journal_snapshot_reports_pending_state() {
    let journal = NfsWriteJournal::new();

    journal.mark_write("z.bin", NfsWriteStability::Unstable, 7);
    journal.mark_write("a.bin", NfsWriteStability::FileSync, 8);
    journal.record_sync_error("a.bin", nfsstat3::NFS3ERR_NOSPC);
    journal.record_sync_result(4, true);
    journal.record_sync_result(9, false);

    let snapshot = journal.snapshot();

    assert_eq!(snapshot.pending_paths, 2);
    assert_eq!(snapshot.paths_with_sync_errors, 1);
    assert_eq!(snapshot.sync_attempts, 2);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 1);
    assert_eq!(snapshot.total_sync_latency_ms, 13);
    assert_eq!(snapshot.last_sync_latency_ms, Some(9));
    assert_eq!(snapshot.max_sync_latency_ms, Some(9));
    assert!(snapshot.oldest_dirty_age_secs.is_some());
    assert!(!snapshot.poisoned);
    assert_eq!(
        snapshot
            .entries
            .into_iter()
            .map(|entry| {
                (
                    entry.path,
                    entry.overlay_version,
                    entry.last_write_stability,
                    entry.dirty_age_secs.is_some(),
                    entry.last_sync_error,
                )
            })
            .collect::<Vec<_>>(),
        vec![
            (
                "a.bin".to_owned(),
                8,
                NfsWriteStability::FileSync,
                true,
                Some(nfsstat3::NFS3ERR_NOSPC)
            ),
            (
                "z.bin".to_owned(),
                7,
                NfsWriteStability::Unstable,
                true,
                None
            )
        ]
    );
}

#[test]
fn nfs_write_journal_follows_rename_and_remove_subtrees() {
    let journal = NfsWriteJournal::new();

    journal.mark_write("src/file.bin", NfsWriteStability::Unstable, 1);
    journal.mark_write("src/nested/model.bin", NfsWriteStability::Unstable, 2);
    journal.mark_write("dst/stale.bin", NfsWriteStability::Unstable, 3);
    journal.rename_subtree("src", "dst");

    assert_eq!(
        journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.path, entry.overlay_version))
            .collect::<Vec<_>>(),
        vec![
            ("dst/file.bin".to_owned(), 1),
            ("dst/nested/model.bin".to_owned(), 2)
        ]
    );

    journal.remove_subtree("dst");
    journal.mark_write("keep.bin", NfsWriteStability::FileSync, 4);
    journal.mark_write("dir/file.bin", NfsWriteStability::Unstable, 5);
    journal.mark_write("dir/nested/file.bin", NfsWriteStability::Unstable, 6);
    journal.remove_subtree("dir");

    assert_eq!(
        journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<_>>(),
        vec!["keep.bin".to_owned()]
    );
}

#[test]
fn nfs_write_journal_sync_all_clears_successful_shutdown_drain() {
    let fixture = journal_sync_fixture(None);
    let journal = NfsWriteJournal::new();

    journal.mark_write("z.bin", NfsWriteStability::Unstable, 1);
    journal.mark_write("a.bin", NfsWriteStability::DataSync, 2);

    journal.sync_all(&fixture.engine).unwrap();

    assert!(journal.pending().unwrap().is_empty());
    assert_eq!(fixture.overlay.synced_paths(), vec!["a.bin", "z.bin"]);
    assert_eq!(fixture.overlay.checkpoints(), 2);
    let snapshot = journal.snapshot();
    assert_eq!(snapshot.pending_paths, 0);
    assert_eq!(snapshot.sync_attempts, 2);
    assert_eq!(snapshot.sync_successes, 2);
    assert_eq!(snapshot.sync_failures, 0);
}

#[test]
fn nfs_write_journal_sync_all_retains_failures_and_continues_shutdown_drain() {
    let fixture = journal_sync_fixture(Some("a-fail.bin"));
    let journal = NfsWriteJournal::new();

    journal.mark_write("z-ok.bin", NfsWriteStability::FileSync, 1);
    journal.mark_write("a-fail.bin", NfsWriteStability::Unstable, 2);

    let error = journal.sync_all(&fixture.engine).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("NFS write journal sync failed for 1 path(s); first failure at a-fail.bin")
    );
    assert_eq!(
        fixture.overlay.synced_paths(),
        vec!["a-fail.bin", "z-ok.bin"]
    );
    assert_eq!(fixture.overlay.checkpoints(), 1);
    assert_eq!(
        journal
            .pending()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.path, entry.last_sync_error))
            .collect::<Vec<_>>(),
        vec![("a-fail.bin".to_owned(), Some(nfsstat3::NFS3ERR_IO))]
    );
    let snapshot = journal.snapshot();
    assert_eq!(snapshot.pending_paths, 1);
    assert_eq!(snapshot.paths_with_sync_errors, 1);
    assert_eq!(snapshot.sync_attempts, 2);
    assert_eq!(snapshot.sync_successes, 1);
    assert_eq!(snapshot.sync_failures, 1);
}
