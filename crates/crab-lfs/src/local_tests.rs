use super::*;

#[tokio::test]
async fn range_verifies_bytes_outside_the_requested_window() {
    let root = tempfile::tempdir().unwrap();
    let oid: [u8; 32] = Sha256::digest(b"abcdef").into();
    let path = object_path(root.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let session = crate::LfsReadSession::default();
    for (body, declared, valid) in [
        (b"abcdef".as_slice(), 6, true),
        (b"abcdeX".as_slice(), 6, false),
        (b"abcde".as_slice(), 6, false),
        (b"abcdefg".as_slice(), 6, false),
        (b"abcdef".as_slice(), 7, false),
    ] {
        std::fs::write(&path, body).unwrap();
        let result = session
            .read_local_range(root.path(), &oid, declared, 1..3, &CancellationToken::new())
            .await;
        if valid {
            assert_eq!(result.unwrap().unwrap(), b"bc".as_slice());
        } else {
            assert!(matches!(result, Err(crate::LfsError::ObjectCorrupt { .. })));
        }
    }
    session.close().await;
}

#[tokio::test]
async fn verified_local_ranges_retain_the_opened_incarnation() {
    let root = tempfile::tempdir().unwrap();
    let body = vec![b'a'; 2 * 1024 * 1024];
    let oid: [u8; 32] = Sha256::digest(&body).into();
    let path = object_path(root.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &body).unwrap();
    let session = crate::LfsReadSession::default();
    let cancel = CancellationToken::new();
    session
        .read_local_range(root.path(), &oid, body.len() as u64, 0..1, &cancel)
        .await
        .unwrap();
    std::fs::rename(&path, root.path().join("retired")).unwrap();
    std::fs::write(&path, vec![b'X'; body.len()]).unwrap();
    let next = session
        .read_local_range(
            root.path(),
            &oid,
            body.len() as u64,
            1024 * 1024..1024 * 1024 + 4,
            &cancel,
        )
        .await;
    session.close().await;
    assert_eq!(next.unwrap().unwrap(), b"aaaa".as_slice());
}

#[tokio::test]
async fn local_absence_differs_from_unreadable_object() {
    let root = tempfile::tempdir().unwrap();
    let session = crate::LfsReadSession::default();
    let cancel = CancellationToken::new();
    let missing = session
        .read_local_range(root.path(), &[0; 32], 3, 0..1, &cancel)
        .await
        .unwrap();
    assert!(missing.is_none());
    let path = object_path(root.path(), &[0; 32]);
    std::fs::create_dir_all(&path).unwrap();
    let invalid = session
        .read_local_range(root.path(), &[0; 32], 3, 0..1, &cancel)
        .await;
    session.close().await;
    assert!(invalid.is_err());
}

#[test]
fn git_storage_selection_includes_linked_worktree_configuration() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let source = root_path.join("source");
    let linked = root_path.join("linked");
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    std::fs::create_dir(&source).unwrap();
    git(&["init", "-b", "main"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
    let include = root_path.join("included.config");
    std::fs::write(&include, "[lfs]\n storage = payloads\n").unwrap();
    git(&["config", "include.path", include.to_str().unwrap()]);
    git(&["worktree", "add", "-b", "linked", linked.to_str().unwrap()]);
    let git_dir = source.join(".git/worktrees/linked");
    assert_eq!(
        storage_from_git(&git_dir).unwrap(),
        source.join(".git/payloads")
    );
}

#[tokio::test]
async fn snapshot_binds_owned_bytes_and_rejects_corruption() {
    for (body, size, valid) in [
        (b"abc".as_slice(), 3, true),
        (b"def".as_slice(), 3, false),
        (b"abc".as_slice(), 2, false),
        (b"abc".as_slice(), 4, false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let destination = directory.path().join("snapshot");
        tokio::fs::write(&source, body).await.unwrap();
        let oid: [u8; 32] = Sha256::digest(b"abc").into();
        let result = snapshot(&source, &destination, &oid, size, &CancellationToken::new()).await;
        if valid {
            tokio::fs::write(source, b"changed").await.unwrap();
            assert!(
                result.unwrap() == *blake3::hash(b"abc").as_bytes()
                    && tokio::fs::read(destination).await.unwrap() == b"abc"
            );
        } else {
            assert!(matches!(result, Err(SnapshotError::Corrupt(_))));
        }
    }
}

#[tokio::test]
async fn cancelled_snapshot_does_not_open_its_paths() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = snapshot(
        Path::new("absent/source"),
        Path::new("absent/output"),
        &[0; 32],
        1,
        &cancel,
    )
    .await;
    assert!(matches!(result, Err(SnapshotError::Cancelled)));
}

#[test]
fn storage_selection_preserves_shared_precedence_and_common_directory() {
    let common = Path::new("repository/.git");
    for (storage, alias, environment, expected) in [
        (None, None, None, "lfs"),
        (Some("primary"), Some("alias"), None, "primary"),
        (None, Some("alias"), None, "alias"),
        (
            Some("primary"),
            Some("alias"),
            Some("environment"),
            "environment",
        ),
    ] {
        let configured = storage_override(storage, alias, environment);
        assert_eq!(
            storage_dir(common, configured.as_deref()),
            common.join(expected)
        );
    }
}
