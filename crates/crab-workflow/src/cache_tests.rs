use super::*;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

fn sample_entry(stage_hash: StageHash) -> StageCacheEntry {
    StageCacheEntry {
        schema_version: ENTRY_SCHEMA_VERSION,
        stage_hash,
        stage_name: "train".to_owned(),
        cmd: CachedCmd::Shell {
            shell: "python train.py".to_owned(),
        },
        outs: vec![CachedOut {
            path: PathBuf::from("out/model.pkl"),
            kind: OutKind::File,
            push: true,
            remote: None,
            file_hash: format!("b3:{}", "ab".repeat(32)),
            size: 42,
            mode: 0o644,
            tree_manifest: None,
        }],
        metrics: vec![],
        plots: vec![],
        executed_at: "2026-01-01T00:00:00.000Z".to_owned(),
        duration_ms: 1000,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "linux-x86_64-crab-0.8.0".to_owned(),
    }
}

#[test]
fn cached_out_push_defaults_true_when_missing() {
    let entry = sample_entry(StageHash([1; 32]));
    let text = serde_json::to_string(&entry).unwrap();
    assert!(!text.contains("\"push\""));

    let parsed: StageCacheEntry = serde_json::from_str(&text).unwrap();
    assert!(parsed.outs[0].push);
    assert!(parsed.remote_push_enabled());
}

#[test]
fn cache_entry_remote_push_disabled_by_local_only_out() {
    let mut entry = sample_entry(StageHash([2; 32]));
    entry.outs[0].push = false;
    assert!(!entry.remote_push_enabled());
}

#[tokio::test(flavor = "multi_thread")]
async fn push_all_skips_local_only_entries() {
    let tmp = TempDir::new().unwrap();
    let mut entry = sample_entry(StageHash([7; 32]));
    entry.outs[0].push = false;
    write_local(tmp.path(), &entry).unwrap();

    let store = crate::WorkflowStore::new(Arc::new(object_store::memory::InMemory::new()));
    let result = push_all_local(&store, "org/repo", tmp.path())
        .await
        .unwrap();

    assert_eq!(result.pushed, 0);
    assert_eq!(result.skipped, 1);
    assert_eq!(result.errors, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_all_reports_malformed_local_entries() {
    let tmp = TempDir::new().unwrap();
    let shard = tmp.path().join("stages/aa");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::write(shard.join("broken.json"), b"not json").unwrap();
    let store = crate::WorkflowStore::new(Arc::new(object_store::memory::InMemory::new()));

    let result = push_all_local(&store, "org/repo", tmp.path())
        .await
        .unwrap();

    assert_eq!(result.errors, 1);
    assert_eq!(result.pushed, 0);
}

#[test]
fn read_missing_returns_none() {
    let tmp = TempDir::new().unwrap();
    let got = read_local(tmp.path(), &StageHash([0; 32])).unwrap();
    assert!(got.is_none());
}

#[test]
fn local_xorb_path_rejects_malformed_hashes() {
    let tmp = TempDir::new().unwrap();
    let error = read_local_xorb(tmp.path(), "../escape").unwrap_err();
    assert!(matches!(error, CrabError::Internal(_)));
}

#[test]
fn local_artifact_read_rejects_oversized_file_before_consuming_it() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("oversized-artifact");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(MAX_STAGE_CACHE_ARTIFACT_BYTES + 1)
        .unwrap();

    let error = read_artifact_file_bounded(&path, "b3:expected").unwrap_err();

    assert!(matches!(error, CrabError::CacheEntryCorrupt { .. }));
}

#[test]
fn write_then_read_roundtrips() {
    let tmp = TempDir::new().unwrap();
    let hash = StageHash([1; 32]);
    let entry = sample_entry(hash);

    write_local(tmp.path(), &entry).unwrap();
    let got = read_local(tmp.path(), &hash).unwrap().unwrap();
    assert_eq!(got, entry);
}

#[test]
fn cached_out_remote_roundtrips() {
    let tmp = TempDir::new().unwrap();
    let hash = StageHash([6; 32]);
    let mut entry = sample_entry(hash);
    entry.outs[0].remote = Some("cold-storage".to_owned());

    write_local(tmp.path(), &entry).unwrap();
    let got = read_local(tmp.path(), &hash).unwrap().unwrap();

    assert_eq!(got.outs[0].remote.as_deref(), Some("cold-storage"));
}

#[tokio::test(flavor = "multi_thread")]
async fn named_output_remote_routes_artifact_xorbs() {
    let primary = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let named = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let mut routes = RemoteArtifactStores::default();
    routes
        .insert("models", named.clone(), "artifact/repo")
        .unwrap();

    let push_tmp = TempDir::new().unwrap();
    let stage_hash = StageHash([8; 32]);
    let bytes = b"model bytes";
    let file_hash = format!("b3:{}", blake3::hash(bytes).to_hex());
    let mut entry = sample_entry(stage_hash);
    entry.outs[0].remote = Some("models".to_owned());
    entry.outs[0].file_hash = file_hash.clone();
    entry.outs[0].size = bytes.len() as u64;
    write_local_xorb(push_tmp.path(), &file_hash, bytes).unwrap();

    push_remote_with_artifact_stores(
        primary.as_ref(),
        "org/repo",
        Some(&routes),
        &entry,
        push_tmp.path(),
    )
    .await
    .unwrap();

    primary
        .head(&remote_manifest_path("org/repo", &stage_hash))
        .await
        .unwrap();
    assert!(
        primary
            .head(&remote_xorb_path("org/repo", &file_hash))
            .await
            .is_err()
    );
    named
        .head(&remote_xorb_path("artifact/repo", &file_hash))
        .await
        .unwrap();

    let pull_tmp = TempDir::new().unwrap();
    let pulled = pull_remote_with_artifact_stores(
        primary.as_ref(),
        "org/repo",
        Some(&routes),
        &stage_hash,
        pull_tmp.path(),
        Some(pull_tmp.path()),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(pulled.outs[0].remote.as_deref(), Some("models"));
    assert_eq!(
        std::fs::read(pull_tmp.path().join("out/model.pkl")).unwrap(),
        bytes
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn named_output_remote_backfills_artifact_when_ref_already_exists() {
    let primary = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let named = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let mut routes = RemoteArtifactStores::default();
    routes
        .insert("models", named.clone(), "artifact/repo")
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let stage_hash = StageHash([10; 32]);
    let bytes = b"model bytes";
    let file_hash = format!("b3:{}", blake3::hash(bytes).to_hex());
    let mut entry = sample_entry(stage_hash);
    entry.outs[0].remote = Some("models".to_owned());
    entry.outs[0].file_hash = file_hash.clone();
    write_local_xorb(tmp.path(), &file_hash, bytes).unwrap();

    let manifest_path = remote_manifest_path("org/repo", &stage_hash);
    primary
        .put(&manifest_path, Bytes::from(canonical_json(&entry).unwrap()))
        .await
        .unwrap();
    primary
        .put(
            &remote_ref_path("org/repo", &stage_hash),
            Bytes::from(manifest_path.as_ref().as_bytes().to_vec()),
        )
        .await
        .unwrap();

    let wrote = push_remote_with_artifact_stores(
        primary.as_ref(),
        "org/repo",
        Some(&routes),
        &entry,
        tmp.path(),
    )
    .await
    .unwrap();

    assert!(!wrote);
    named
        .head(&remote_xorb_path("artifact/repo", &file_hash))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn named_output_remote_requires_configured_route() {
    let primary = crate::WorkflowStore::new(Arc::new(object_store::memory::InMemory::new()));
    let tmp = TempDir::new().unwrap();
    let bytes = b"model bytes";
    let file_hash = format!("b3:{}", blake3::hash(bytes).to_hex());
    let mut entry = sample_entry(StageHash([9; 32]));
    entry.outs[0].remote = Some("models".to_owned());
    entry.outs[0].file_hash = file_hash.clone();
    write_local_xorb(tmp.path(), &file_hash, bytes).unwrap();

    let error = push_remote(&primary, "org/repo", &entry, tmp.path())
        .await
        .unwrap_err();

    match error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(key, "workflow.remotes.models");
            assert!(origin.contains("output declares remote"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_cache_rejects_traversal_before_materialization() {
    let primary = crate::WorkflowStore::new(Arc::new(object_store::memory::InMemory::new()));
    let tmp = TempDir::new().unwrap();
    let stage_hash = StageHash([12; 32]);
    let mut entry = sample_entry(stage_hash);
    entry.outs[0].path = PathBuf::from("../escape.txt");
    let manifest_path = remote_manifest_path("org/repo", &stage_hash);
    primary
        .put(&manifest_path, Bytes::from(canonical_json(&entry).unwrap()))
        .await
        .unwrap();

    let error = pull_remote(
        &primary,
        "org/repo",
        &stage_hash,
        tmp.path(),
        Some(tmp.path()),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CrabError::CacheEntryInvalid { .. }));
    assert!(!tmp.path().join("escape.txt").exists());
}

#[test]
fn canonical_json_has_sorted_keys() {
    let tmp = TempDir::new().unwrap();
    let hash = StageHash([2; 32]);
    let entry = sample_entry(hash);
    write_local(tmp.path(), &entry).unwrap();

    let bytes = std::fs::read(entry_path(tmp.path(), &hash)).unwrap();
    let s = std::str::from_utf8(&bytes).unwrap();
    // Top-level keys must appear in alphabetical order.
    let attempts = s.find("\"attempts\"").unwrap();
    let duration = s.find("\"duration_ms\"").unwrap();
    let stage_hash = s.find("\"stage_hash\"").unwrap();
    assert!(attempts < duration, "attempts should precede duration_ms");
    assert!(
        duration < stage_hash,
        "duration_ms should precede stage_hash"
    );
}

#[test]
fn newer_schema_is_refused() {
    let tmp = TempDir::new().unwrap();
    let hash = StageHash([3; 32]);
    let path = entry_path(tmp.path(), &hash);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Stamp a future schema version on disk.
    std::fs::write(&path, br#"{"schema_version":999,"stage_hash":{"0":[0]}}"#).unwrap();

    let err = read_local(tmp.path(), &hash).unwrap_err();
    assert!(matches!(err, CrabError::CacheEntrySchemaNewer { found, .. } if found == 999));
}

#[test]
fn corrupt_json_yields_corrupt_error() {
    let tmp = TempDir::new().unwrap();
    let hash = StageHash([4; 32]);
    let path = entry_path(tmp.path(), &hash);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not json").unwrap();
    let err = read_local(tmp.path(), &hash).unwrap_err();
    assert!(matches!(err, CrabError::WorkflowJournalCorrupt { .. }));
}

#[test]
fn overwrite_policy_allows_write_when_target_absent() {
    let decision = overwrite_policy(
        "train",
        Path::new("out.txt"),
        &CachedOut {
            path: PathBuf::from("out.txt"),
            kind: OutKind::File,
            push: true,
            remote: None,
            file_hash: "b3:aa".to_owned(),
            size: 1,
            mode: 0o644,
            tree_manifest: None,
        },
        None,
        OverwriteFlags::default(),
    )
    .unwrap();
    assert_eq!(decision, OverwriteDecision::Write);
}

#[test]
fn overwrite_policy_no_op_when_hash_matches() {
    let incoming = CachedOut {
        path: PathBuf::from("out.txt"),
        kind: OutKind::File,
        push: true,
        remote: None,
        file_hash: "b3:aa".to_owned(),
        size: 1,
        mode: 0o644,
        tree_manifest: None,
    };
    let current = CurrentFile {
        file_hash: "b3:aa".to_owned(),
        mode: 0o644,
        git_dirty: false,
    };
    let decision = overwrite_policy(
        "train",
        Path::new("out.txt"),
        &incoming,
        Some(&current),
        OverwriteFlags::default(),
    )
    .unwrap();
    assert_eq!(decision, OverwriteDecision::NoOp);
}

#[test]
fn overwrite_policy_refuses_hash_mismatch_with_no_overwrite() {
    let incoming = CachedOut {
        path: PathBuf::from("out.txt"),
        kind: OutKind::File,
        push: true,
        remote: None,
        file_hash: "b3:aa".to_owned(),
        size: 1,
        mode: 0o644,
        tree_manifest: None,
    };
    let current = CurrentFile {
        file_hash: "b3:bb".to_owned(),
        mode: 0o644,
        git_dirty: false,
    };
    let err = overwrite_policy(
        "train",
        Path::new("out.txt"),
        &incoming,
        Some(&current),
        OverwriteFlags {
            force: false,
            no_overwrite: true,
        },
    )
    .unwrap_err();
    assert!(matches!(err, CrabError::StageOverwriteConflict { .. }));
}

#[test]
fn overwrite_policy_refuses_dirty_git_without_force() {
    let incoming = CachedOut {
        path: PathBuf::from("out.txt"),
        kind: OutKind::File,
        push: true,
        remote: None,
        file_hash: "b3:aa".to_owned(),
        size: 1,
        mode: 0o644,
        tree_manifest: None,
    };
    let current = CurrentFile {
        file_hash: "b3:bb".to_owned(),
        mode: 0o644,
        git_dirty: true,
    };
    let err = overwrite_policy(
        "train",
        Path::new("out.txt"),
        &incoming,
        Some(&current),
        OverwriteFlags::default(),
    )
    .unwrap_err();
    assert!(matches!(err, CrabError::StageOverwriteConflict { .. }));
}

#[test]
fn overwrite_policy_allows_dirty_git_with_force() {
    let incoming = CachedOut {
        path: PathBuf::from("out.txt"),
        kind: OutKind::File,
        push: true,
        remote: None,
        file_hash: "b3:aa".to_owned(),
        size: 1,
        mode: 0o644,
        tree_manifest: None,
    };
    let current = CurrentFile {
        file_hash: "b3:bb".to_owned(),
        mode: 0o644,
        git_dirty: true,
    };
    let decision = overwrite_policy(
        "train",
        Path::new("out.txt"),
        &incoming,
        Some(&current),
        OverwriteFlags {
            force: true,
            no_overwrite: false,
        },
    )
    .unwrap();
    assert_eq!(decision, OverwriteDecision::Write);
}
