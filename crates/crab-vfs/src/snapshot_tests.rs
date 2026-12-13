use super::*;

#[test]
fn lfs_classification_and_snapshot_round_trip_preserve_payload_identity() {
    let pointer = crab_git::LfsPointer {
        oid: [9; 32],
        size: 6 * 1024 * 1024,
        extensions: Vec::new(),
    };
    let (size, classified) = classify_blob(&pointer.serialize(), None).unwrap();
    let node = BaseNode {
        path: "large.bin".into(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("a".repeat(40)),
        pointer: classified,
        size,
    };
    let decoded = deserialize_base_node(&serialize_base_node(&node)).unwrap();
    assert_eq!(
        (decoded.size, decoded.pointer),
        (pointer.size, Some(FilePointer::Lfs(pointer)))
    );
}

#[test]
fn lfs_extensions_fail_before_exposing_transformed_object_bytes() {
    let pointer = b"version https://git-lfs.github.com/spec/v1\next-0-test sha256:0000000000000000000000000000000000000000000000000000000000000000\noid sha256:1111111111111111111111111111111111111111111111111111111111111111\nsize 6\n";
    assert!(matches!(
        classify_blob(pointer, None),
        Err(CrabError::Configuration { .. })
    ));
}

fn sample_pointer() -> Pointer {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    Pointer {
        file_hash: h,
        size: 1_048_576,
        shard_hint: None,
    }
}

fn make_file_node(path: &str, size: u64) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("abcd1234".to_owned()),
        pointer: None,
        size,
    }
}

fn make_dir_node(path: &str) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::Dir,
        mode: 0o040_000,
        object_oid: None,
        pointer: None,
        size: 0,
    }
}

fn make_pointer_node(path: &str) -> BaseNode {
    let ptr = sample_pointer();
    let size = ptr.size;
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("deadbeef".to_owned()),
        pointer: Some(crate::blob::FilePointer::Crab(ptr)),
        size,
    }
}

fn temp_store() -> (tempfile::TempDir, SnapshotStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SNAPSHOT_DB_FILE);
    let store = SnapshotStore::open_or_create(&path).unwrap();
    (dir, store)
}

// --- BaseNode serialization round-trip ---

#[test]
fn base_node_file_round_trip() {
    let node = make_file_node("src/main.rs", 4096);
    let bytes = serialize_base_node(&node);
    let decoded = deserialize_base_node(&bytes).unwrap();
    assert_eq!(node, decoded);
}

#[test]
fn base_node_dir_round_trip() {
    let node = make_dir_node("src");
    let bytes = serialize_base_node(&node);
    let decoded = deserialize_base_node(&bytes).unwrap();
    assert_eq!(node, decoded);
}

#[test]
fn base_node_symlink_round_trip() {
    let node = BaseNode {
        path: "link".to_owned(),
        node_type: NodeType::Symlink,
        mode: 0o120_000,
        object_oid: Some("cafe0000".to_owned()),
        pointer: None,
        size: 10,
    };
    let bytes = serialize_base_node(&node);
    let decoded = deserialize_base_node(&bytes).unwrap();
    assert_eq!(node, decoded);
}

#[test]
fn base_node_pointer_round_trip() {
    let node = make_pointer_node("data/model.safetensors");
    let bytes = serialize_base_node(&node);
    let decoded = deserialize_base_node(&bytes).unwrap();
    assert_eq!(node, decoded);
}

// --- SnapshotStore tests ---

#[test]
fn empty_store_has_no_generation() {
    let (_dir, store) = temp_store();
    assert_eq!(store.current_generation().unwrap(), None);
    assert_eq!(store.head_oid().unwrap(), None);
    assert_eq!(store.ref_name().unwrap(), None);
}

#[test]
fn publish_and_query_generation() {
    let (_dir, store) = temp_store();
    let nodes = vec![
        make_dir_node("src"),
        make_file_node("src/main.rs", 100),
        make_file_node("README.md", 50),
    ];

    store
        .publish_generation("aabbccdd", "refs/heads/main", &nodes)
        .unwrap();

    assert_eq!(store.current_generation().unwrap(), Some(1));
    assert_eq!(store.head_oid().unwrap().as_deref(), Some("aabbccdd"));
    assert_eq!(
        store.ref_name().unwrap().as_deref(),
        Some("refs/heads/main")
    );

    // Query individual nodes.
    let node = store.get_node(1, "src/main.rs").unwrap().unwrap();
    assert_eq!(node.size, 100);
    assert_eq!(node.node_type, NodeType::File);

    let dir = store.get_node(1, "src").unwrap().unwrap();
    assert_eq!(dir.node_type, NodeType::Dir);

    // Missing node.
    assert!(store.get_node(1, "nonexistent").unwrap().is_none());
    // Wrong generation.
    assert!(store.get_node(99, "src/main.rs").unwrap().is_none());
}

#[test]
fn list_children_root() {
    let (_dir, store) = temp_store();
    let nodes = vec![
        make_dir_node("src"),
        make_file_node("src/main.rs", 100),
        make_file_node("README.md", 50),
        make_dir_node("docs"),
        make_file_node("docs/guide.md", 200),
    ];

    store
        .publish_generation("aabb", "refs/heads/main", &nodes)
        .unwrap();

    let root_children = store.list_children(1, "").unwrap();
    let paths: Vec<&str> = root_children.iter().map(|n| n.path.as_str()).collect();
    assert!(paths.contains(&"src"));
    assert!(paths.contains(&"README.md"));
    assert!(paths.contains(&"docs"));
    // Nested entries should not appear at root level.
    assert!(!paths.contains(&"src/main.rs"));
    assert!(!paths.contains(&"docs/guide.md"));
}

#[test]
fn list_children_subdir() {
    let (_dir, store) = temp_store();
    let nodes = vec![
        make_dir_node("src"),
        make_file_node("src/main.rs", 100),
        make_file_node("src/lib.rs", 200),
        make_dir_node("src/utils"),
        make_file_node("src/utils/helper.rs", 50),
    ];

    store
        .publish_generation("aabb", "refs/heads/main", &nodes)
        .unwrap();

    let src_children = store.list_children(1, "src").unwrap();
    let paths: Vec<&str> = src_children.iter().map(|n| n.path.as_str()).collect();
    assert!(paths.contains(&"src/main.rs"));
    assert!(paths.contains(&"src/lib.rs"));
    assert!(paths.contains(&"src/utils"));
    // Nested entries should not appear.
    assert!(!paths.contains(&"src/utils/helper.rs"));
}

#[test]
fn list_children_page_uses_name_cursor() {
    let (_dir, store) = temp_store();
    let nodes = (0..10)
        .map(|index| make_file_node(&format!("data/file-{index:02}.bin"), 1))
        .collect::<Vec<_>>();
    store
        .publish_generation("aabb", "refs/heads/main", &nodes)
        .unwrap();

    let page = store
        .list_children_page(1, "data", Some("file-04.bin"), 3)
        .unwrap();
    assert_eq!(
        page.iter()
            .map(|node| node.path.as_str())
            .collect::<Vec<_>>(),
        vec!["data/file-05.bin", "data/file-06.bin", "data/file-07.bin"]
    );
}

#[test]
fn multiple_generations_and_prune() {
    let (_dir, store) = temp_store();

    // Generation 1.
    store
        .publish_generation("oid1", "refs/heads/main", &[make_file_node("a.txt", 10)])
        .unwrap();
    assert_eq!(store.current_generation().unwrap(), Some(1));

    // Generation 2.
    store
        .publish_generation("oid2", "refs/heads/main", &[make_file_node("b.txt", 20)])
        .unwrap();
    assert_eq!(store.current_generation().unwrap(), Some(2));

    // Generation 1 should still be queryable (keep current and previous).
    assert!(store.get_node(1, "a.txt").unwrap().is_some());
    assert!(store.get_node(2, "b.txt").unwrap().is_some());

    // Generation 3 — should prune generation 1.
    store
        .publish_generation("oid3", "refs/heads/main", &[make_file_node("c.txt", 30)])
        .unwrap();
    assert_eq!(store.current_generation().unwrap(), Some(3));

    // Generation 1 should be pruned.
    assert!(store.get_node(1, "a.txt").unwrap().is_none());
    // Generation 2 still available.
    assert!(store.get_node(2, "b.txt").unwrap().is_some());
    // Generation 3 available.
    assert!(store.get_node(3, "c.txt").unwrap().is_some());
}

#[test]
fn pointer_node_stored_and_retrieved() {
    let (_dir, store) = temp_store();
    let node = make_pointer_node("model.bin");
    store
        .publish_generation("oid1", "refs/heads/main", std::slice::from_ref(&node))
        .unwrap();

    let retrieved = store.get_node(1, "model.bin").unwrap().unwrap();
    assert_eq!(retrieved.pointer, node.pointer);
    assert_eq!(retrieved.size, 1_048_576);
}

#[cfg(any(feature = "fuse", feature = "nfs"))]
#[tokio::test]
async fn fetched_literal_keeps_exact_git_metadata_beside_native_hydration() {
    use bytes::Bytes;
    let cache = tempfile::tempdir().unwrap();
    let content = Bytes::from_static(b"real native payload");
    let mut fixture = crate::test_support::StoredPointer::new(cache.path(), content.clone()).await;
    let literal = Pointer {
        file_hash: fixture.pointer.file_hash,
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    fixture = fixture.with_catalog_literals(&[literal.clone()]).await;
    let reader = crab_read::PointerReader::new(Some(fixture.context.hydrator.clone()), None, None);
    let (_dir, store) = temp_store();
    let oid = crab_git::pointer_intent::blob_id(&literal)
        .unwrap()
        .to_string();
    let mut node = make_file_node("report.bin", 0);
    node.object_oid = Some(oid.clone());
    store
        .publish_generation("aabb", "refs/heads/main", &[node])
        .unwrap();
    let before = fixture.origin.requests().len();
    assert_eq!(
        store
            .update_node_from_blob(1, "report.bin", &literal, Some(&reader))
            .unwrap(),
        (literal.len() as u64, None)
    );
    assert_eq!(fixture.origin.requests().len(), before);
    let after = store.get_node(1, "report.bin").unwrap().unwrap();
    assert_eq!(after.object_oid, Some(oid));
    assert_eq!(after.size, literal.len() as u64);
    assert!(after.pointer.is_none());
    let native = fixture.pointer.serialize();
    let (size, pointer) = classify_blob(&native, Some(&reader)).unwrap();
    assert_eq!(size, content.len() as u64);
    assert!(matches!(pointer, Some(FilePointer::Crab(_))));
    let result = reader
        .read_range(
            &fixture.pointer,
            0..content.len() as u64,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.bytes, content);
    fixture.context.catalog.shutdown().await.unwrap();
}

#[test]
fn update_node_from_blob_backfills_ordinary_blob_size() {
    let (_dir, store) = temp_store();
    let node = make_file_node("readme.md", 0);
    store
        .publish_generation("aabb", "refs/heads/main", &[node])
        .unwrap();

    // Size starts at 0.
    let before = store.get_node(1, "readme.md").unwrap().unwrap();
    assert_eq!(before.size, 0);

    // Backfill with actual size.
    let blob = vec![b'x'; 1234];
    let result = store
        .update_node_from_blob(1, "readme.md", &blob, None)
        .unwrap();

    let after = store.get_node(1, "readme.md").unwrap().unwrap();
    assert_eq!(result, (1234, None));
    assert_eq!(after.size, 1234);
    // Other fields unchanged.
    assert_eq!(after.node_type, NodeType::File);
    assert_eq!(after.mode, 0o100_644);
    assert_eq!(after.object_oid.as_deref(), Some("abcd1234"));
}

#[test]
fn update_node_from_blob_records_pointer_logical_size() {
    let (_dir, store) = temp_store();
    let pointer = Pointer {
        file_hash: [7; 32],
        size: 1_048_576,
        shard_hint: None,
    };
    let blob = pointer.serialize();
    let mut node = make_file_node("model.bin", 0);
    node.object_oid = Some(
        crab_git::pointer_intent::blob_id(&blob)
            .unwrap()
            .to_string(),
    );
    store
        .publish_generation("aabb", "refs/heads/main", &[node])
        .unwrap();

    let result = store
        .update_node_from_blob(1, "model.bin", &blob, None)
        .unwrap();

    let after = store.get_node(1, "model.bin").unwrap().unwrap();
    assert_eq!(result, (pointer.size, Some(pointer.clone().into())));
    assert_eq!(after.size, pointer.size);
    assert_eq!(after.pointer, Some(pointer.into()));
}

#[test]
fn fetched_pointer_with_wrong_git_identity_cannot_change_snapshot_metadata() {
    let (_dir, store) = temp_store();
    let node = make_file_node("report.bin", 0);
    store
        .publish_generation("aabb", "refs/heads/main", &[node.clone()])
        .unwrap();
    let bytes = Pointer {
        file_hash: [7; 32],
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    assert!(
        store
            .update_node_from_blob(1, "report.bin", &bytes, None)
            .is_err()
    );
    assert_eq!(store.get_node(1, "report.bin").unwrap(), Some(node));
}

#[test]
fn update_node_from_blob_missing_node_returns_classification() {
    let (_dir, store) = temp_store();
    store
        .publish_generation("aabb", "refs/heads/main", &[make_file_node("a.txt", 10)])
        .unwrap();

    // Updating a non-existent path succeeds silently.
    let result = store
        .update_node_from_blob(1, "nonexistent.txt", b"content", None)
        .unwrap();

    // Original node unchanged.
    assert_eq!(result, (7, None));
    let node = store.get_node(1, "a.txt").unwrap().unwrap();
    assert_eq!(node.size, 10);
}

#[test]
fn update_node_from_blob_wrong_generation_is_noop() {
    let (_dir, store) = temp_store();
    store
        .publish_generation("aabb", "refs/heads/main", &[make_file_node("a.txt", 0)])
        .unwrap();

    // Wrong generation — no update.
    let result = store
        .update_node_from_blob(99, "a.txt", &vec![b'x'; 500], None)
        .unwrap();

    assert_eq!(result, (500, None));
    let node = store.get_node(1, "a.txt").unwrap().unwrap();
    assert_eq!(node.size, 0);
}

// --- Snapshot builder tests (require git) ---

#[test]
fn build_snapshot_on_real_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();

    let status = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let Ok(s) = status else {
        eprintln!("skipping test: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping test: git init failed");
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status();

    // Create files: a regular file and a pointer file.
    std::fs::write(repo_dir.join("hello.txt"), b"hello world\n").unwrap();
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(repo_dir.join("src/main.rs"), b"fn main() {}\n").unwrap();

    let pointer_content = format!(
        "version https://crab.dev/spec/v1\nfile-hash {}\nsize 999999\n",
        "ab".repeat(32)
    );
    std::fs::write(repo_dir.join("model.bin"), pointer_content.as_bytes()).unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    let head_sha = String::from_utf8(output.stdout).unwrap().trim().to_string();

    if head_sha.len() != 40 {
        eprintln!("skipping test: could not get HEAD sha");
        return;
    }

    let git_dir = repo_dir.join(".git");
    let nodes = build_snapshot(&git_dir, &head_sha).unwrap();

    // Should have: src (dir), hello.txt, src/main.rs, model.bin
    assert!(
        nodes.len() >= 4,
        "expected at least 4 nodes, got {}",
        nodes.len()
    );

    let hello = nodes.iter().find(|n| n.path == "hello.txt");
    assert!(hello.is_some(), "hello.txt not found");
    let hello = hello.unwrap();
    assert_eq!(hello.node_type, NodeType::File);
    assert_eq!(hello.size, 12); // "hello world\n"
    assert!(hello.pointer.is_none());
    assert!(hello.object_oid.is_some());

    let model = nodes.iter().find(|n| n.path == "model.bin");
    assert!(model.is_some(), "model.bin not found");
    let model = model.unwrap();
    assert_eq!(model.node_type, NodeType::File);
    assert!(model.pointer.is_some());
    assert_eq!(model.size, 999_999); // from pointer, not blob size

    let src_dir = nodes.iter().find(|n| n.path == "src");
    assert!(src_dir.is_some(), "src dir not found");
    assert_eq!(src_dir.unwrap().node_type, NodeType::Dir);

    let main_rs = nodes.iter().find(|n| n.path == "src/main.rs");
    assert!(main_rs.is_some(), "src/main.rs not found");
    assert_eq!(main_rs.unwrap().node_type, NodeType::File);

    let streamed = SnapshotStore::open_or_create(&repo_dir.join("streamed.sqlite")).unwrap();
    let streamed_count = streamed
        .publish_generation_from_git(&git_dir, &head_sha, "refs/heads/main", None)
        .unwrap();
    assert_eq!(streamed_count, nodes.len());
    assert_eq!(
        streamed.get_node(1, "model.bin").unwrap().unwrap(),
        model.clone()
    );
}

#[test]
fn build_snapshot_errors_on_missing_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    // No objects/ directory.

    let result = build_snapshot(&git_dir, &"a".repeat(40));
    assert!(result.is_err());
}
