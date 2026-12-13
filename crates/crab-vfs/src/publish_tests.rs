use super::*;
use crate::engine::{BaseRenameEntry, OverlayWriter};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;

fn temp_overlay() -> (tempfile::TempDir, OverlayPaths, OverlayStore) {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    (dir, paths, store)
}

#[test]
fn inspect_overlay_reports_all_change_kinds_and_estimated_upload() {
    let (_dir, paths, store) = temp_overlay();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"new").unwrap();
    store.mkdir("dir", 0o040_755).unwrap();
    store.remove("gone.txt").unwrap();

    let diff = inspect_overlay(&paths).unwrap();
    assert_eq!(diff.changes.len(), 3);
    assert_eq!(diff.estimated_upload_bytes, 3);
    assert_eq!(diff.deletion_count, 1);
}

#[test]
fn inspect_and_export_overlay_ignore_macos_appledouble_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"new").unwrap();
    store.create_file("._new.txt", 0o100_644).unwrap();
    store.write_file("._new.txt", 0, b"sidecar").unwrap();
    store.create_file("nested/._other.txt", 0o100_644).unwrap();
    store
        .write_file("nested/._other.txt", 0, b"sidecar")
        .unwrap();

    let diff = inspect_overlay(&paths).unwrap();
    assert_eq!(diff.changes.len(), 1);
    assert_eq!(diff.changes[0].path, "new.txt");
    assert_eq!(diff.estimated_upload_bytes, 3);

    let export_dir = dir.path().join("export");
    let exported = export_overlay(&paths, &export_dir).unwrap();
    assert_eq!(exported.changes.len(), 1);
    assert_eq!(
        std::fs::read_to_string(export_dir.join("new.txt")).unwrap(),
        "new"
    );
    assert!(!export_dir.join("._new.txt").exists());
    assert!(!export_dir.join("nested/._other.txt").exists());
}

#[test]
fn offline_export_rejects_a_cache_owned_by_a_live_helper() {
    let (root, paths, _store) = temp_overlay();
    let _owner = crate::clone_cache::MountCacheLock::acquire(&paths.cache_dir).unwrap();
    let destination = root.path().join("review");
    let result = export_overlay(&paths, &destination);
    assert!(result.is_err());
    assert!(!destination.exists());
}

#[test]
fn export_overlay_rejects_its_own_backing_directory() {
    let (_dir, paths, store) = temp_overlay();
    store.create_file("retained.txt", 0o100_644).unwrap();
    store
        .write_file("retained.txt", 0, b"unpublished bytes")
        .unwrap();

    let result = export_overlay(&paths, &paths.upper_dir);

    assert_eq!(
        std::fs::read(paths.upper_dir.join("retained.txt")).unwrap(),
        b"unpublished bytes"
    );
    assert!(
        result.is_err(),
        "export must reject its own source directory"
    );
}

#[test]
fn export_destination_rejects_a_path_in_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("retained.txt", 0o100_644).unwrap();
    store
        .write_file("retained.txt", 0, b"unpublished bytes")
        .unwrap();
    let view = dir.path().join("view");
    std::fs::create_dir(&view).unwrap();
    let destination = view.join("export");

    let result = prepare_export_destination(&paths, &destination, Some(&view));

    assert!(
        !destination.exists(),
        "rejection must precede writes into the mounted view"
    );
    assert!(result.is_err());
}

#[cfg(unix)]
#[test]
fn export_overlay_rejects_symlink_aliases_without_mutating_sources() {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("retained.txt", 0o100_644).unwrap();
    store
        .write_file("retained.txt", 0, b"unpublished bytes")
        .unwrap();
    let alias = dir.path().join("cache-alias");
    std::os::unix::fs::symlink(&paths.cache_dir, &alias).unwrap();
    let existing = dir.path().join("existing");
    std::fs::create_dir(&existing).unwrap();
    std::os::unix::fs::symlink(
        paths.upper_dir.join("retained.txt"),
        existing.join("retained.txt"),
    )
    .unwrap();

    for destination in [alias.join("export"), existing] {
        assert!(export_overlay(&paths, &destination).is_err());
        assert_eq!(
            std::fs::read(paths.upper_dir.join("retained.txt")).unwrap(),
            b"unpublished bytes"
        );
    }
    assert!(!paths.cache_dir.join("export").exists());
}

#[test]
fn export_overlay_copies_backing_files_and_deletion_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("nested/new.txt", 0o100_644).unwrap();
    store.write_file("nested/new.txt", 0, b"new").unwrap();
    store.remove("gone.txt").unwrap();

    let export_dir = dir.path().join("export");
    let diff = export_overlay(&paths, &export_dir).unwrap();

    assert_eq!(diff.changes.len(), 2);
    assert_eq!(
        std::fs::read_to_string(export_dir.join("nested/new.txt")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(export_dir.join(DELETIONS_MANIFEST)).unwrap(),
        "gone.txt\n"
    );
}

#[cfg(unix)]
#[test]
fn export_overlay_preserves_symlink_entries() {
    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store
        .create_symlink("nested/link.txt", "../target.txt", 0o777)
        .unwrap();

    let export_dir = dir.path().join("export");
    let diff = export_overlay(&paths, &export_dir).unwrap();

    assert_eq!(diff.changes.len(), 1);
    assert_eq!(diff.changes[0].kind, OverlayChangeKind::Symlink);
    assert_eq!(
        std::fs::read_link(export_dir.join("nested/link.txt")).unwrap(),
        PathBuf::from("../target.txt")
    );
}

#[cfg(unix)]
#[test]
fn export_overlay_preserves_executable_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("bin/tool", 0o100_755).unwrap();
    store.write_file("bin/tool", 0, b"#!/bin/sh\n").unwrap();

    let export_dir = dir.path().join("export");
    let diff = export_overlay(&paths, &export_dir).unwrap();

    assert_eq!(diff.changes.len(), 1);
    assert_eq!(
        std::fs::metadata(export_dir.join("bin/tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}

#[test]
fn reset_overlay_clears_entries_and_upper_dir() {
    let (_dir, paths, store) = temp_overlay();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"new").unwrap();

    let diff = reset_overlay(&paths).unwrap();

    assert_eq!(diff.changes.len(), 1);
    assert!(paths.db_path.exists());
    assert!(paths.upper_dir.exists());
    assert_eq!(store.dirty_count().unwrap(), 0);
    assert!(!paths.upper_dir.join("new.txt").exists());
}

#[test]
fn reset_overlay_clears_an_open_store_view() {
    let (_dir, paths, live_store) = temp_overlay();
    live_store.create_file("new.txt", 0o100_644).unwrap();
    live_store.write_file("new.txt", 0, b"new").unwrap();
    live_store.remove("gone.txt").unwrap();

    let diff = reset_overlay(&paths).unwrap();

    assert_eq!(diff.changes.len(), 2);
    assert_eq!(live_store.dirty_count().unwrap(), 0);
    assert!(live_store.get("new.txt").is_none());
    assert!(live_store.get("gone.txt").is_none());
    assert!(!paths.upper_dir.join("new.txt").exists());
}

#[test]
fn frozen_overlay_rejects_writes_until_guard_drops() {
    let (_dir, _paths, store) = temp_overlay();

    {
        let _freeze = store.freeze_writes().unwrap();
        let err = store.create_file("new.txt", 0o100_644).unwrap_err();
        assert!(matches!(err, CrabError::Forbidden { .. }));
    }

    store.create_file("new.txt", 0o100_644).unwrap();
}

#[test]
fn apply_records_skips_precomputed_crab_overlay_files() {
    let (_dir, _paths, store) = temp_overlay();
    store.create_file("models/model.bin", 0o100_644).unwrap();
    store.write_file("models/model.bin", 0, b"large").unwrap();
    store.create_file("notes.txt", 0o100_644).unwrap();
    store.write_file("notes.txt", 0, b"small").unwrap();
    let records = store.records().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let skipped = std::collections::HashSet::from(["models/model.bin".to_owned()]);

    apply_records(&records, worktree.path(), &skipped, &[]).unwrap();

    assert!(!worktree.path().join("models/model.bin").exists());
    assert_eq!(
        std::fs::read_to_string(worktree.path().join("notes.txt")).unwrap(),
        "small"
    );
}

#[test]
fn overlay_changes_git_policy_detects_root_and_nested_attrs() {
    let (_dir, _paths, store) = temp_overlay();
    store
        .create_file("models/.gitattributes", 0o100_644)
        .unwrap();
    store
        .write_file("models/.gitattributes", 0, b"*.bin filter=crab\n")
        .unwrap();

    assert!(overlay_changes_git_policy(&store.records().unwrap()));
}

#[test]
fn commit_overlay_skips_create_then_delete_noop() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("scratch.bin", 0o100_644).unwrap();
    store
        .write_file("scratch.bin", 0, &patterned_bytes(64 * 1024))
        .unwrap();
    store.remove("scratch.bin").unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.commit_oid.is_none());
    assert!(result.diff.changes.is_empty());
    assert!(!result.overlay_cleaned);
    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
        fixture.base_oid
    );
}

#[tokio::test]
async fn offline_commit_preserves_captured_literal_in_the_new_snapshot() {
    let fixture = GitFixture::new();
    let content = bytes::Bytes::from_static(b"native sibling content");
    let native = crate::test_support::StoredPointer::new(fixture.root.path(), content).await;
    let literal = crab_types::pointer::Pointer {
        file_hash: native.pointer.file_hash,
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    let native = native.with_catalog_literals(&[literal.clone()]).await;
    let reader = crab_read::PointerReader::new(Some(native.context.hydrator.clone()), None, None);
    std::fs::write(fixture.worktree.join("report.bin"), &literal).unwrap();
    git_in(&fixture.worktree, ["add", "report.bin"]);
    git_in(&fixture.worktree, ["commit", "-m", "ordinary report"]);
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation_from_git(
            &fixture.bare_git_dir,
            &oid,
            "refs/heads/main",
            Some(&reader),
        )
        .unwrap();
    let before = snapshot.get_node(1, "report.bin").unwrap().unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("notes.txt", 0o100_644).unwrap();
    store
        .write_file("notes.txt", 0, b"new ordinary note")
        .unwrap();
    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "overlay with retained report".into(),
            push: false,
        },
        Some(&reader),
    )
    .unwrap();
    assert!(result.commit_oid.is_some());
    let after = snapshot.get_node(2, "report.bin").unwrap().unwrap();
    assert_eq!(after, before);
    assert_eq!(after.size, literal.len() as u64);
    assert!(after.pointer.is_none());
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(&fixture.bare_git_dir)
        .args(["show", "refs/heads/main:report.bin"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, literal);
    native.context.catalog.shutdown().await.unwrap();
}

#[test]
fn commit_overlay_creates_commit_updates_snapshot_and_cleans_overlay() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    let commit_oid = result.commit_oid.as_deref().unwrap();
    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["show", "refs/heads/main:new.txt"]),
        "overlay content"
    );
    assert_eq!(
        SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
            .unwrap()
            .head_oid()
            .unwrap()
            .as_deref(),
        Some(commit_oid)
    );
    assert!(result.overlay_cleaned);
    assert_eq!(
        OverlayStore::open(&paths.db_path, &paths.upper_dir)
            .unwrap()
            .dirty_count()
            .unwrap(),
        0
    );
    assert!(!paths.upper_dir.join("new.txt").exists());
    assert!(
        paths
            .cache_dir
            .join("publish/transactions")
            .join(format!("{}.json", result.transaction_id))
            .exists()
    );
}

#[test]
fn commit_overlay_pushes_existing_local_commit_when_overlay_is_clean() {
    let fixture = GitFixture::new();
    let push_remote = fixture.root.path().join("push-remote.git");
    git_in(
        fixture.root.path(),
        [
            "clone",
            "--bare",
            fixture.worktree.to_str().unwrap(),
            push_remote.to_str().unwrap(),
        ],
    );
    git_stdout(
        &fixture.bare_git_dir,
        ["config", "remote.origin.url", push_remote.to_str().unwrap()],
    );
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();

    let committed = commit_overlay(
        &OverlayCommitOptions {
            cache_dir: cache_dir.clone(),
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();
    let commit_oid = committed.commit_oid.unwrap();
    assert_eq!(
        git_stdout(&push_remote, ["rev-parse", "refs/heads/main"]),
        fixture.base_oid
    );

    let pushed = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish existing commit".to_owned(),
            push: true,
        },
        None,
    )
    .unwrap();

    assert_eq!(pushed.commit_oid.as_deref(), Some(commit_oid.as_str()));
    assert!(pushed.pushed);
    assert_eq!(
        git_stdout(&push_remote, ["rev-parse", "refs/heads/main"]),
        commit_oid
    );
}

#[cfg(unix)]
#[test]
fn commit_overlay_does_not_checkout_unchanged_base_files() {
    let fixture = GitFixture::new();
    std::fs::write(
        fixture.worktree.join(".gitattributes"),
        "base.txt filter=checkout-probe\n",
    )
    .unwrap();
    git_in(&fixture.worktree, ["add", ".gitattributes"]);
    git_in(&fixture.worktree, ["commit", "-m", "add checkout probe"]);
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let base_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
    let marker = fixture.root.path().join("base-file-checked-out");
    let smudge = format!("sh -c 'touch {}; cat'", marker.display());
    git_stdout(
        &fixture.bare_git_dir,
        ["config", "filter.checkout-probe.smudge", &smudge],
    );

    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();

    commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(!marker.exists());
}

#[test]
fn overlay_ignore_edits_retain_local_namespaces_and_keep_tracked_edits() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    for path in ["empty", "local", "pending"] {
        store.mkdir(path, 0o040_755).unwrap();
    }
    for (path, bytes) in [
        (
            ".gitignore",
            b"base.txt\nlocal/\npending/*\n!pending/keep.txt\n".as_slice(),
        ),
        ("base.txt", b"tracked edit".as_slice()),
        ("local/secret.bin", b"local bytes".as_slice()),
        ("pending/ignored.txt", b"ignored bytes".as_slice()),
        ("pending/keep.txt", b"committed bytes".as_slice()),
    ] {
        store.create_file(path, 0o100_644).unwrap();
        store.write_file(path, 0, bytes).unwrap();
    }
    let options = OverlayCommitOptions {
        cache_dir,
        git_dir: fixture.bare_git_dir.clone(),
        ref_name: "refs/heads/main".into(),
        message: "policy edit".into(),
        push: false,
    };
    let first = commit_overlay(&options, None).unwrap();
    let before = rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap();
    let second = commit_overlay(&options, None).unwrap();
    let reopened = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    assert_eq!(
        (
            first.overlay_cleaned,
            second.commit_oid,
            reopened.dirty_paths().unwrap(),
            std::fs::read(paths.upper_dir.join("local/secret.bin")).unwrap(),
            std::fs::read(paths.upper_dir.join("pending/ignored.txt")).unwrap(),
            git_stdout_bytes(&fixture.bare_git_dir, ["show", "refs/heads/main:base.txt"]),
            rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap()
        ),
        (
            false,
            None,
            vec![
                "empty".to_owned(),
                "local".to_owned(),
                "local/secret.bin".to_owned(),
                "pending/ignored.txt".to_owned()
            ],
            b"local bytes".to_vec(),
            b"ignored bytes".to_vec(),
            b"tracked edit".to_vec(),
            before
        )
    );
}

#[test]
fn ignored_only_commit_preserves_bytes_without_creating_a_commit() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    // Repository-local excludes also apply without any tracked .gitignore.
    std::fs::write(fixture.bare_git_dir.join("info/exclude"), "ignored.bin\n").unwrap();
    store.create_file("ignored.bin", 0o100_644).unwrap();
    store
        .write_file("ignored.bin", 0, b"private bytes")
        .unwrap();
    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "nothing selected".into(),
            push: false,
        },
        None,
    )
    .unwrap();
    assert_eq!(
        (
            result.commit_oid,
            result.diff.changes.len(),
            result.overlay_cleaned,
            std::fs::read(paths.upper_dir.join("ignored.bin")).unwrap()
        ),
        (None, 0, false, b"private bytes".to_vec())
    );
}

#[test]
fn failed_adoption_retry_retires_only_the_recorded_committed_scope() {
    struct RejectView {
        base: String,
        seen: Vec<String>,
    }
    impl CommitView for RejectView {
        fn head_oid(&self) -> Result<Option<String>> {
            Ok(Some(self.base.clone()))
        }
        fn install(
            &mut self,
            _: &OverlayCommitOptions,
            _: &str,
            records: &[OverlayRecord],
        ) -> Result<()> {
            self.seen = records.iter().map(|record| record.path.clone()).collect();
            Err(CrabError::Internal("injected adoption failure".into()))
        }
    }
    let fixture = GitFixture::new();
    std::fs::write(fixture.bare_git_dir.join("info/exclude"), "ignored.bin\n").unwrap();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    for path in ["ignored.bin", "included.txt"] {
        store.create_file(path, 0o100_644).unwrap();
        store.write_file(path, 0, b"retained bytes").unwrap();
    }
    let options = OverlayCommitOptions {
        cache_dir,
        git_dir: fixture.bare_git_dir.clone(),
        ref_name: "refs/heads/main".into(),
        message: "adoption scope".into(),
        push: false,
    };
    let mut view = RejectView {
        base: fixture.base_oid.clone(),
        seen: Vec::new(),
    };
    assert!(commit_overlay_with_view(&options, &mut view).is_err());
    let first = rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap();
    let mut recorded = read_publish_transactions(&options.cache_dir)
        .unwrap()
        .into_iter()
        .find(|transaction| transaction.commit_oid.as_deref() == Some(first.as_str()))
        .unwrap();
    let correct_scope = recorded.published_paths.clone();
    recorded.published_paths = Some(vec!["ignored.bin".into()]);
    write_transaction(&options.cache_dir, &recorded).unwrap();
    assert!(
        commit_overlay(&options, None).is_err()
            && paths.upper_dir.join("included.txt").exists()
            && paths.upper_dir.join("ignored.bin").exists()
    );
    recorded.published_paths = correct_scope;
    write_transaction(&options.cache_dir, &recorded).unwrap();
    let retry = commit_overlay(&options, None).unwrap();
    assert_eq!(
        (
            view.seen,
            retry.commit_oid,
            store.dirty_paths().unwrap(),
            std::fs::read(paths.upper_dir.join("ignored.bin")).unwrap()
        ),
        (
            vec!["included.txt".to_owned()],
            Some(first),
            vec!["ignored.bin".to_owned()],
            b"retained bytes".to_vec()
        )
    );
}

#[test]
fn recorded_publication_without_scope_cannot_retire_backing_bytes() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("pending.txt", 0o100_644).unwrap();
    store
        .write_file("pending.txt", 0, b"must remain local")
        .unwrap();
    let id = write_recorded_publish_transaction(
        &cache_dir,
        &fixture.base_oid,
        &fixture.base_oid,
        false,
        &store.records().unwrap(),
    );
    let mut transaction = read_publish_transactions(&cache_dir).unwrap().remove(0);
    transaction.published_paths = None;
    write_transaction(&cache_dir, &transaction).unwrap();
    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir,
            ref_name: "refs/heads/main".into(),
            message: "unknown cleanup scope".into(),
            push: false,
        },
        None,
    );
    assert!(
        matches!(result, Err(CrabError::CorruptObject { path, .. }) if path == id)
            && std::fs::read(paths.upper_dir.join("pending.txt")).unwrap() == b"must remain local"
    );
}

#[test]
fn publication_retains_ignored_bytes_for_all_content_types() {
    for filter in [None, Some("crab"), Some("lfs")] {
        let fixture = GitFixture::new();
        std::fs::write(fixture.worktree.join(".gitignore"), "ignored.bin\n").unwrap();
        if let Some(filter) = filter {
            std::fs::write(
                fixture.worktree.join(".gitattributes"),
                format!("*.bin filter={filter} -text\n"),
            )
            .unwrap();
        }
        git_in(&fixture.worktree, ["add", "."]);
        git_in(&fixture.worktree, ["commit", "-m", "policy"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        for path in ["ignored.bin", "included.txt"] {
            store.create_file(path, 0o100_644).unwrap();
            store.write_file(path, 0, b"user bytes").unwrap();
        }
        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "retain ignored content".into(),
                push: false,
            },
            None,
        )
        .unwrap();
        let retained = store.records().unwrap();
        assert_eq!(
            (
                git_tree_contains(&fixture.bare_git_dir, "refs/heads/main", "ignored.bin"),
                retained.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
                std::fs::read(paths.upper_dir.join("ignored.bin")).ok(),
                result.overlay_cleaned
            ),
            (
                false,
                vec!["ignored.bin"],
                Some(b"user bytes".to_vec()),
                false
            ),
            "filter {filter:?}"
        );
    }
}

#[test]
fn commit_overlay_respects_base_gitignore_without_full_checkout() {
    let fixture = GitFixture::new();
    std::fs::write(fixture.worktree.join(".gitignore"), "ignored.txt\n").unwrap();
    git_in(&fixture.worktree, ["add", ".gitignore"]);
    git_in(&fixture.worktree, ["commit", "-m", "add ignore policy"]);
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let base_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("ignored.txt", 0o100_644).unwrap();
    store.write_file("ignored.txt", 0, b"ignored").unwrap();
    store.create_file("included.txt", 0o100_644).unwrap();
    store.write_file("included.txt", 0, b"included").unwrap();

    commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(!git_tree_contains(
        &fixture.bare_git_dir,
        "refs/heads/main",
        "ignored.txt"
    ));
    assert!(git_tree_contains(
        &fixture.bare_git_dir,
        "refs/heads/main",
        "included.txt"
    ));
}

#[test]
fn commit_overlay_push_failure_keeps_local_ref_retryable() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();

    let missing_remote = fixture.root.path().join("missing-origin.git");
    git_stdout(
        &fixture.bare_git_dir,
        [
            "config",
            "remote.origin.url",
            missing_remote.to_str().unwrap(),
        ],
    );
    let err = commit_overlay(
        &OverlayCommitOptions {
            cache_dir: cache_dir.clone(),
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: true,
        },
        None,
    )
    .unwrap_err();

    assert!(err.to_string().contains("git push failed"));
    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
        fixture.base_oid
    );
    assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);

    let retry_remote = fixture.root.path().join("retry-origin.git");
    git_in(
        fixture.root.path(),
        [
            "clone",
            "--bare",
            fixture.worktree.to_str().unwrap(),
            retry_remote.to_str().unwrap(),
        ],
    );
    git_stdout(
        &fixture.bare_git_dir,
        [
            "config",
            "remote.origin.url",
            retry_remote.to_str().unwrap(),
        ],
    );

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay retry".to_owned(),
            push: true,
        },
        None,
    )
    .unwrap();

    let commit_oid = result.commit_oid.as_deref().unwrap();
    assert!(result.pushed);
    assert!(result.overlay_cleaned);
    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
        commit_oid
    );
    assert_eq!(
        git_stdout(&retry_remote, ["show", "refs/heads/main:new.txt"]),
        "overlay content"
    );
}

#[test]
fn commit_overlay_records_precommit_failure_and_preserves_overlay() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();

    let error = commit_overlay(
        &OverlayCommitOptions {
            cache_dir: cache_dir.clone(),
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/missing".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap_err();

    let transactions = read_publish_transactions(&cache_dir).unwrap();
    assert_eq!(transactions.len(), 1);
    assert_eq!(transactions[0].status, "failed");
    assert_eq!(
        transactions[0].error.as_deref(),
        Some(error.to_string().as_str())
    );
    assert!(transactions[0].commit_oid.is_none());
    assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);
}

#[test]
fn commit_overlay_recovers_recorded_pushed_transaction_and_cleans_overlay() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();
    let records = store.records().unwrap();

    std::fs::write(fixture.worktree.join("new.txt"), "overlay content").unwrap();
    git_in(&fixture.worktree, ["add", "new.txt"]);
    git_in(
        &fixture.worktree,
        ["commit", "-m", "already published overlay"],
    );
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let commit_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
    let transaction_id = write_recorded_publish_transaction(
        &cache_dir,
        &fixture.base_oid,
        &commit_oid,
        true,
        &records,
    );

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir: cache_dir.clone(),
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay retry".to_owned(),
            push: true,
        },
        None,
    )
    .unwrap();

    assert_eq!(result.transaction_id, transaction_id);
    assert_eq!(result.commit_oid.as_deref(), Some(commit_oid.as_str()));
    assert!(result.pushed);
    assert!(result.overlay_cleaned);
    assert_eq!(
        OverlayStore::open(&paths.db_path, &paths.upper_dir)
            .unwrap()
            .dirty_count()
            .unwrap(),
        0
    );
    assert!(!paths.upper_dir.join("new.txt").exists());
    assert_eq!(
        SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
            .unwrap()
            .head_oid()
            .unwrap()
            .as_deref(),
        Some(commit_oid.as_str())
    );
    let transaction_path = cache_dir
        .join("publish/transactions")
        .join(format!("{transaction_id}.json"));
    let transaction: PublishTransaction =
        serde_json::from_slice(&std::fs::read(transaction_path).unwrap()).unwrap();
    assert_eq!(transaction.status, "pushed_cleaned");
    assert!(transaction.error.is_none());
}

#[test]
fn commit_overlay_rejects_recorded_publish_when_overlay_changed_before_retry() {
    for same_stats in [false, true] {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();
        let records = store.records().unwrap();

        std::fs::write(fixture.worktree.join("new.txt"), "overlay content").unwrap();
        git_in(&fixture.worktree, ["add", "new.txt"]);
        git_in(
            &fixture.worktree,
            ["commit", "-m", "already published overlay"],
        );
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let commit_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
        write_recorded_publish_transaction(
            &cache_dir,
            &fixture.base_oid,
            &commit_oid,
            true,
            &records,
        );
        if same_stats {
            let backing = store.get_backing_path("new.txt").unwrap();
            let modified = std::fs::metadata(&backing).unwrap().modified().unwrap();
            std::fs::write(&backing, b"OVERLAY CONTENT").unwrap();
            std::fs::File::options()
                .write(true)
                .open(backing)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        } else {
            store.create_file("later.txt", 0o100_644).unwrap();
            store.write_file("later.txt", 0, b"later change").unwrap();
        }

        let err = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish changed overlay retry".to_owned(),
                push: true,
            },
            None,
        )
        .unwrap_err();

        assert!(err.to_string().contains("base ref moved"));
        assert_eq!(
            inspect_overlay(&paths).unwrap().changes.len(),
            if same_stats { 1 } else { 2 }
        );
        assert_eq!(
            SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
                .unwrap()
                .head_oid()
                .unwrap()
                .as_deref(),
            Some(fixture.base_oid.as_str())
        );
    }
}

#[test]
fn update_published_ref_aligns_after_successful_push_local_race() {
    let fixture = GitFixture::new();
    fixture.advance_main("local race");

    update_published_ref(
        &fixture.bare_git_dir,
        "refs/heads/main",
        &fixture.base_oid,
        Some(&fixture.base_oid),
        true,
    )
    .unwrap();

    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
        fixture.base_oid
    );
}

#[test]
fn update_unpushed_ref_rejects_local_race() {
    let fixture = GitFixture::new();
    fixture.advance_main("local race");
    let moved_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);

    let err = update_published_ref(
        &fixture.bare_git_dir,
        "refs/heads/main",
        &fixture.base_oid,
        Some(&fixture.base_oid),
        false,
    )
    .unwrap_err();

    assert!(err.to_string().contains("git update-ref failed"));
    assert_eq!(
        git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
        moved_oid
    );
}

#[test]
fn commit_overlay_preserves_renamed_directory_children() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.mkdir("old", 0o040_755).unwrap();
    store.create_file("old/child.txt", 0o100_644).unwrap();
    store
        .write_file("old/child.txt", 0, b"child content")
        .unwrap();
    store.rename("old", "new").unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish renamed directory".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.overlay_cleaned);
    assert_eq!(
        git_stdout(
            &fixture.bare_git_dir,
            ["show", "refs/heads/main:new/child.txt"]
        ),
        "child content"
    );
    assert!(!git_tree_contains(
        &fixture.bare_git_dir,
        "refs/heads/main",
        "old/child.txt"
    ));
}

#[test]
fn commit_overlay_moves_base_directory_without_overlay_upload() {
    let fixture = GitFixture::new();
    std::fs::create_dir_all(fixture.worktree.join("models")).unwrap();
    let content = patterned_bytes(2 * 1024 * 1024);
    std::fs::write(fixture.worktree.join("models/model.bin"), &content).unwrap();
    git_in(&fixture.worktree, ["add", "models/model.bin"]);
    git_in(&fixture.worktree, ["commit", "-m", "add base model"]);
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let base_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
    let model_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD:models/model.bin"]);

    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(
            &base_oid,
            "refs/heads/main",
            &[
                crate::snapshot::BaseNode {
                    path: "models".to_owned(),
                    node_type: crate::snapshot::NodeType::Dir,
                    mode: 0o040_755,
                    object_oid: None,
                    pointer: None,
                    size: 0,
                },
                crate::snapshot::BaseNode {
                    path: "models/model.bin".to_owned(),
                    node_type: crate::snapshot::NodeType::File,
                    mode: 0o100_644,
                    object_oid: Some(model_oid.clone()),
                    pointer: None,
                    size: content.len() as u64,
                },
            ],
        )
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store
        .rename_base_subtree(&[
            BaseRenameEntry {
                old_path: "models".to_owned(),
                new_path: "renamed-models".to_owned(),
                node_type: crate::snapshot::NodeType::Dir,
                mode: 0o040_755,
                size: 0,
                source_oid: None,
            },
            BaseRenameEntry {
                old_path: "models/model.bin".to_owned(),
                new_path: "renamed-models/model.bin".to_owned(),
                node_type: crate::snapshot::NodeType::File,
                mode: 0o100_644,
                size: content.len() as u64,
                source_oid: Some(model_oid),
            },
        ])
        .unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish base directory rename".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.overlay_cleaned);
    assert_eq!(result.diff.estimated_upload_bytes, 0);
    assert_eq!(
        git_stdout_bytes(
            &fixture.bare_git_dir,
            ["show", "refs/heads/main:renamed-models/model.bin"]
        ),
        content
    );
    assert!(!git_tree_contains(
        &fixture.bare_git_dir,
        "refs/heads/main",
        "models/model.bin"
    ));
}

#[test]
fn commit_overlay_stages_lfs_payload_without_a_filter_driver() {
    use sha2::{Digest, Sha256};
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    let content = patterned_bytes(64 * 1024);
    store.create_file(".gitattributes", 0o100_644).unwrap();
    store
        .write_file(".gitattributes", 0, b"*.bin filter=lfs diff=lfs -text\n")
        .unwrap();
    store.create_file("model.bin", 0o100_755).unwrap();
    store.write_file("model.bin", 0, &content).unwrap();
    commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "LFS overlay".into(),
            push: false,
        },
        None,
    )
    .unwrap();
    let blob = git_stdout_bytes(&fixture.bare_git_dir, ["show", "refs/heads/main:model.bin"]);
    let pointer = crab_git::LfsPointer::parse(&blob).unwrap();
    let storage = crab_lfs::local::storage_from_git(&fixture.bare_git_dir).unwrap();
    assert_eq!(
        (
            pointer.oid,
            pointer.size,
            std::fs::read(crab_lfs::local::object_path(&storage, &pointer.oid)).unwrap()
        ),
        (
            Sha256::digest(&content).into(),
            content.len() as u64,
            content
        )
    );
}

#[test]
fn commit_overlay_uses_git_filter_precedence_for_mixed_payloads() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    let content = patterned_bytes(64 * 1024);
    for (path, bytes) in [
        (".gitattributes", b"*.bin filter=crab -text\n".as_slice()),
        (
            "nested/.gitattributes",
            b"*.bin filter=lfs -text\nplain.bin -filter\n".as_slice(),
        ),
        ("crab.bin", content.as_slice()),
        ("nested/lfs.bin", content.as_slice()),
        ("nested/plain.bin", content.as_slice()),
    ] {
        store.create_file(path, 0o100_644).unwrap();
        store.write_file(path, 0, bytes).unwrap();
    }
    commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "mixed content".into(),
            push: false,
        },
        None,
    )
    .unwrap();
    let blob = |path| git_stdout_bytes(&fixture.bare_git_dir, ["show", path]);
    assert!(
        Pointer::parse(&blob("refs/heads/main:crab.bin")).is_ok()
            && crab_git::LfsPointer::parse(&blob("refs/heads/main:nested/lfs.bin")).is_ok()
            && blob("refs/heads/main:nested/plain.bin") == content
    );
}

#[test]
fn unsupported_lfs_extensions_preserve_overlay_and_ref() {
    let fixture = GitFixture::new();
    git_stdout(
        &fixture.bare_git_dir,
        ["config", "lfs.extension.zip.clean", "gzip"],
    );
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    for (path, bytes) in [
        (".gitattributes", b"*.bin filter=lfs -text\n".as_slice()),
        ("model.bin", b"retain these bytes".as_slice()),
    ] {
        store.create_file(path, 0o100_644).unwrap();
        store.write_file(path, 0, bytes).unwrap();
    }
    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "unsupported extension".into(),
            push: false,
        },
        None,
    );
    assert!(
        matches!(result, Err(CrabError::Configuration { .. }))
            && rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap() == fixture.base_oid
            && store.records().unwrap().len() == 2
    );
}

#[test]
fn commit_overlay_writes_crab_tracked_file_as_pointer_and_stages_chunks() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    let content = patterned_bytes(2 * 1024 * 1024);
    store
        .create_file("models/.gitattributes", 0o100_644)
        .unwrap();
    store
        .write_file(
            "models/.gitattributes",
            0,
            b"*.bin filter=crab diff=crab -text\n",
        )
        .unwrap();
    store.create_file("models/model.bin", 0o100_644).unwrap();
    store.write_file("models/model.bin", 0, &content).unwrap();
    store.set_mode("models/model.bin", 0o100_755).unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.overlay_cleaned);
    let pointer_bytes = git_stdout_bytes(
        &fixture.bare_git_dir,
        ["show", "refs/heads/main:models/model.bin"],
    );
    assert_ne!(pointer_bytes, content);
    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.size, content.len() as u64);
    assert_eq!(pointer.file_hash, *blake3::hash(&content).as_bytes());
    assert_eq!(
        git_stdout(
            &fixture.bare_git_dir,
            ["ls-tree", "refs/heads/main", "models/model.bin"],
        )
        .split_whitespace()
        .next(),
        Some("100755")
    );

    let staging_root = crate::repository::staging_root_for_git_dir(&fixture.bare_git_dir).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (published_recipe, staged_chunks) = rt.block_on(async {
        let staging = crab_staging::StagingAreaReadOnly::open(staging_root)
            .await
            .unwrap();
        let file_hash = MerkleHash::from(pointer.file_hash);
        (
            staging.published_recipe_for_file(&file_hash).unwrap(),
            staging.chunks_for_file(&file_hash).unwrap(),
        )
    });
    assert!(published_recipe.is_some());
    assert!(!staged_chunks.is_empty());
}

#[test]
fn commit_overlay_streams_stable_crab_file_from_overlay_backing() {
    let fixture = GitFixture::new();
    std::fs::create_dir_all(fixture.worktree.join("models")).unwrap();
    std::fs::write(
        fixture.worktree.join("models/.gitattributes"),
        "*.bin filter=crab diff=crab -text\n",
    )
    .unwrap();
    git_in(&fixture.worktree, ["add", "models/.gitattributes"]);
    git_in(&fixture.worktree, ["commit", "-m", "track models"]);
    git_in(
        &fixture.worktree,
        [
            "push",
            fixture.bare_git_dir.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    let base_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);

    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    let content = patterned_bytes(2 * 1024 * 1024);
    store.create_file("models/model.bin", 0o100_755).unwrap();
    store.write_file("models/model.bin", 0, &content).unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish stable attrs overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.overlay_cleaned);
    let pointer_bytes = git_stdout_bytes(
        &fixture.bare_git_dir,
        ["show", "refs/heads/main:models/model.bin"],
    );
    assert_ne!(pointer_bytes, content);
    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.size, content.len() as u64);
    assert_eq!(pointer.file_hash, *blake3::hash(&content).as_bytes());
    assert_eq!(
        git_stdout(
            &fixture.bare_git_dir,
            ["ls-tree", "refs/heads/main", "models/model.bin"],
        )
        .split_whitespace()
        .next(),
        Some("100755")
    );

    let staging_root = crate::repository::staging_root_for_git_dir(&fixture.bare_git_dir).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let staged_chunks = rt.block_on(async {
        let staging = crab_staging::StagingAreaReadOnly::open(staging_root)
            .await
            .unwrap();
        staging
            .chunks_for_file(&MerkleHash::from(pointer.file_hash))
            .unwrap()
    });
    assert!(!staged_chunks.is_empty());
}

#[cfg(unix)]
#[test]
fn commit_overlay_preserves_symlink_entry() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store
        .create_symlink("nested/link.txt", "../base.txt", 0o777)
        .unwrap();

    let result = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish symlink".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap();

    assert!(result.overlay_cleaned);
    assert_eq!(
        git_stdout(
            &fixture.bare_git_dir,
            ["ls-tree", "refs/heads/main", "nested/link.txt"],
        )
        .split_whitespace()
        .next(),
        Some("120000")
    );
    assert_eq!(
        git_stdout(
            &fixture.bare_git_dir,
            ["show", "refs/heads/main:nested/link.txt"]
        ),
        "../base.txt"
    );
}

#[test]
fn commit_overlay_rejects_moved_base_ref_and_keeps_overlay() {
    let fixture = GitFixture::new();
    let cache_dir = fixture.root.path().join("cache");
    let paths = OverlayPaths::from_cache_dir(&cache_dir);
    let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
    snapshot
        .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
        .unwrap();
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
    store.create_file("new.txt", 0o100_644).unwrap();
    store.write_file("new.txt", 0, b"overlay content").unwrap();
    fixture.advance_main("remote change");

    let err = commit_overlay(
        &OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".to_owned(),
            message: "publish overlay".to_owned(),
            push: false,
        },
        None,
    )
    .unwrap_err();

    assert!(err.to_string().contains("base ref moved"));
    assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);
}

struct GitFixture {
    _git_env: crate::test_support::CleanGitEnvGuard,
    root: tempfile::TempDir,
    worktree: PathBuf,
    bare_git_dir: PathBuf,
    base_oid: String,
}

impl GitFixture {
    fn new() -> Self {
        let git_env = crate::test_support::CleanGitEnvGuard::new();
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("work");
        std::fs::create_dir(&worktree).unwrap();
        git_in(&worktree, ["init", "--initial-branch=main"]);
        git_in(&worktree, ["config", "user.name", "Crab Test"]);
        git_in(
            &worktree,
            ["config", "user.email", "crab-test@example.invalid"],
        );
        std::fs::write(worktree.join("base.txt"), "base").unwrap();
        git_in(&worktree, ["add", "base.txt"]);
        git_in(&worktree, ["commit", "-m", "initial"]);
        let base_oid = git_in_stdout(&worktree, ["rev-parse", "HEAD"]);
        let bare_git_dir = root.path().join("origin.git");
        git_in(
            root.path(),
            [
                "clone",
                "--bare",
                worktree.to_str().unwrap(),
                bare_git_dir.to_str().unwrap(),
            ],
        );
        git_stdout(&bare_git_dir, ["config", "user.name", "Crab Test"]);
        git_stdout(
            &bare_git_dir,
            ["config", "user.email", "crab-test@example.invalid"],
        );

        Self {
            _git_env: git_env,
            root,
            worktree,
            bare_git_dir,
            base_oid,
        }
    }

    fn advance_main(&self, content: &str) {
        std::fs::write(self.worktree.join("remote.txt"), content).unwrap();
        git_in(&self.worktree, ["add", "remote.txt"]);
        git_in(&self.worktree, ["commit", "-m", "remote change"]);
        git_in(
            &self.worktree,
            [
                "push",
                self.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
    }
}

fn patterned_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|idx| (idx % 251) as u8).collect()
}

fn write_recorded_publish_transaction(
    cache_dir: &Path,
    base_oid: &str,
    commit_oid: &str,
    pushed: bool,
    records: &[OverlayRecord],
) -> String {
    let suffix = commit_oid.chars().take(12).collect::<String>();
    let id = format!("publish-recorded-{suffix}");
    let published_paths = records
        .iter()
        .map(|record| record.path.clone())
        .collect::<Vec<_>>();
    let transaction = PublishTransaction {
        id: id.clone(),
        status: if pushed {
            "pushed".to_owned()
        } else {
            "committed".to_owned()
        },
        ref_name: "refs/heads/main".to_owned(),
        base_oid: Some(base_oid.to_owned()),
        commit_oid: Some(commit_oid.to_owned()),
        pushed,
        error: Some("cleanup failed".to_owned()),
        overlay_fingerprint: overlay_records_fingerprint(records, &published_paths).unwrap(),
        published_paths: Some(published_paths),
    };
    write_transaction(cache_dir, &transaction).unwrap();
    id
}

fn git_in<const N: usize>(dir: &Path, args: [&str; N]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_in_stdout<const N: usize>(dir: &Path, args: [&str; N]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_stdout_bytes<const N: usize>(git_dir: &Path, args: [&str; N]) -> Vec<u8> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git_stdout<const N: usize>(git_dir: &Path, args: [&str; N]) -> String {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_tree_contains(git_dir: &Path, treeish: &str, path: &str) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["cat-file", "-e", &format!("{treeish}:{path}")])
        .output()
        .unwrap()
        .status
        .success()
}
