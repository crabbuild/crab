use std::fs;
use std::sync::Arc;

use bytes::Bytes;
use crab_xet::chunker::GearChunker;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use sha2::Digest;

use super::repack::RepackedFile;
use super::*;

#[tokio::test]
async fn manifest_source_cannot_authorize_view() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    crab_metadata::manifest_store::create_manifest(
        &store,
        &router,
        &crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    let result = read_source_view_identity(&router).await;
    let refused = matches!(result, Err(AuthServerError::NotFound { ref path }) if path == router.capsule_root_path().as_ref());
    if let Ok(source) = result {
        source.lookup.close().await.unwrap();
    }
    assert!(
        refused,
        "a valid manifest cannot replace Capsule source authority"
    );
}

#[test]
fn view_prefix_includes_source_scope_generation_and_digest() {
    let prefix = view_prefix("org/repo", &"A".repeat(64), 7, "deadbeef");

    assert_eq!(
        prefix,
        format!("org/repo/acl-views/v2/{}/7-deadbeef", "a".repeat(64))
    );
}

#[test]
fn normalize_pathspecs_deduplicates_and_sorts() {
    let paths = normalize_pathspecs(
        &[
            "src/**".to_owned(),
            "README.md".to_owned(),
            "src/**".to_owned(),
        ],
        "read_path",
    )
    .unwrap();

    assert_eq!(paths, vec!["README.md".to_owned(), "src/**".to_owned()]);
}

#[test]
fn normalize_pathspec_rejects_unsafe_paths() {
    for path in [
        "",
        " src/**",
        "/src/**",
        "src//main.rs",
        "src/../secret",
        "src\nx",
    ] {
        assert!(
            normalize_pathspec(path, "read_path").is_err(),
            "expected {path:?} to be rejected"
        );
    }
}

#[test]
fn validate_scope_hash_requires_64_hex_chars() {
    assert!(validate_scope_hash(&"f".repeat(64)).is_ok());
    assert!(validate_scope_hash("deadbeef").is_err());
    assert!(validate_scope_hash(&"z".repeat(64)).is_err());
}

#[tokio::test]
async fn copy_lfs_objects_rehomes_visible_objects_under_view_prefix() {
    let store = Store::new(Arc::new(InMemory::new()));
    let source = LfsObjectStore::new(store.clone(), "org/repo");
    let view = LfsObjectStore::new(store.clone(), "org/repo/acl-views/v2/scope/view");
    let data = Bytes::from_static(b"hello");
    let oid: [u8; 32] = sha2::Sha256::digest(&data).into();
    source.put(&oid, data.clone()).await.unwrap();
    let pointer = LfsPointer {
        oid,
        size: data.len() as u64,
        extensions: Vec::new(),
    };

    copy_lfs_objects(
        store,
        "org/repo",
        "org/repo/acl-views/v2/scope/view",
        &[pointer],
    )
    .await
    .unwrap();

    assert_eq!(view.verify(&oid).await.unwrap(), data);
}

#[tokio::test]
async fn build_filtered_view_keeps_allowed_crab_content_view_local() {
    let store = Store::new(Arc::new(InMemory::new()));
    let source_repo = "org/repo";
    let view_prefix = "org/repo/acl-views/v2/scope/1-deadbeef";
    let temp = tempfile::tempdir().unwrap();

    let content = b"allowed source content".repeat(65_537);
    let file_hash = MerkleHash::from(*blake3::hash(&content).as_bytes());
    let mut chunker = GearChunker::new();
    let mut chunks = chunker.feed(&content);
    if let Some(last) = chunker.finalize() {
        chunks.push(last);
    }
    let chunk_hashes: Vec<MerkleHash> = chunks.iter().map(|chunk| chunk.hash).collect();
    let mut builder = XorbBuilder::new();
    for chunk in &chunks {
        builder.push(chunk, RunId(0)).unwrap();
    }
    let source_xorbs = builder.finalize().unwrap();
    let source_xorb_hash = source_xorbs[0].hash;
    let source_router = view_store_layout(&store, source_repo);
    let source_objects = ViewCrabObjects {
        files: vec![RepackedFile {
            file_hash,
            size: content.len() as u64,
            chunk_hashes,
        }],
        xorbs: source_xorbs,
    };

    let pointer = Pointer {
        file_hash: file_hash.into(),
        size: content.len() as u64,
        shard_hint: None,
    };
    let work = temp.path().join("work");
    fs::create_dir_all(work.join("src")).unwrap();
    fs::create_dir_all(work.join("secret")).unwrap();
    run_git(["init", path_str(&work).unwrap()], None).unwrap();
    run_git(
        [
            "-C",
            path_str(&work).unwrap(),
            "config",
            "user.email",
            "view-test@example.com",
        ],
        None,
    )
    .unwrap();
    run_git(
        [
            "-C",
            path_str(&work).unwrap(),
            "config",
            "user.name",
            "View Test",
        ],
        None,
    )
    .unwrap();
    fs::write(work.join("src").join("allowed.bin"), pointer.serialize()).unwrap();
    let literal = Pointer {
        shard_hint: Some([9; 32]),
        ..pointer.clone()
    }
    .serialize();
    let hidden_literal = Pointer {
        shard_hint: Some([8; 32]),
        ..pointer.clone()
    }
    .serialize();
    let literal_oid = crab_git::pointer_intent::blob_id(&literal)
        .unwrap()
        .to_string();
    let hidden_oid = crab_git::pointer_intent::blob_id(&hidden_literal)
        .unwrap()
        .to_string();
    fs::write(work.join("src/literal.txt"), &literal).unwrap();
    fs::write(work.join("secret/literal.txt"), &hidden_literal).unwrap();
    fs::write(work.join("secret").join("hidden.txt"), b"denied").unwrap();
    run_git(["-C", path_str(&work).unwrap(), "add", "."], None).unwrap();
    run_git(
        [
            "-C",
            path_str(&work).unwrap(),
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{literal_oid},src/link"),
        ],
        None,
    )
    .unwrap();
    run_git(
        ["-C", path_str(&work).unwrap(), "commit", "-m", "source"],
        None,
    )
    .unwrap();
    let source_bare = temp.path().join("source.git");
    run_git(
        [
            "clone",
            "--bare",
            path_str(&work).unwrap(),
            path_str(&source_bare).unwrap(),
        ],
        None,
    )
    .unwrap();

    publish_filtered_capsule_view(
        source_repo,
        source_repo,
        &"b".repeat(64),
        &store,
        &source_bare,
        source_objects,
        BTreeMap::from([
            (literal_oid.clone(), literal.len() as u64),
            (hidden_oid.clone(), hidden_literal.len() as u64),
        ]),
    )
    .await
    .unwrap();
    let source = read_source_view_identity(&source_router).await.unwrap();
    store
        .delete(&source_router.capsule_root_path())
        .await
        .unwrap();
    build_filtered_view(
        &source_router,
        view_prefix,
        &source,
        &["src/**".to_owned()],
        &["secret/**".to_owned()],
    )
    .await
    .unwrap();
    source.lookup.close().await.unwrap();

    let view_router = view_store_layout(&store, view_prefix);
    let view = read_source_view_identity(&view_router).await.unwrap();
    assert!(
        view.lookup
            .is_literal_blob(&literal_oid, literal.len() as u64)
            .unwrap()
    );
    assert!(
        !view
            .lookup
            .is_literal_blob(&hidden_oid, hidden_literal.len() as u64)
            .unwrap()
    );
    let visibility = view.view.git_visibility_index().await.unwrap();
    assert!(
        view.view
            .refs()
            .iter()
            .all(|(name, tip)| visibility.contains_hex_in_ref(name, tip))
    );
    let view_git = temp.path().join("view.git");
    materialize_bare(&view_router, &view.view, &view_git)
        .await
        .unwrap();

    let tree = run_git_capture(
        [
            "--git-dir",
            path_str(&view_git).unwrap(),
            "ls-tree",
            "-r",
            "--name-only",
            view.view.head(),
        ],
        None,
    )
    .unwrap();
    assert!(tree.contains("src/allowed.bin"));
    for path in ["src/literal.txt", "src/link"] {
        let actual = run_git_capture(
            [
                "--git-dir",
                path_str(&view_git).unwrap(),
                "show",
                &format!("{}:{path}", view.view.head()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(actual.as_bytes(), literal.as_slice());
    }
    assert!(!tree.contains("secret/hidden.txt"));
    let log_names = run_git_capture(
        [
            "--git-dir",
            path_str(&view_git).unwrap(),
            "log",
            "--name-only",
            "--all",
            "--format=",
        ],
        None,
    )
    .unwrap();
    assert!(log_names.contains("src/allowed.bin"));
    assert!(!log_names.contains("secret/hidden.txt"));
    let objects = run_git_capture(
        [
            "--git-dir",
            path_str(&view_git).unwrap(),
            "rev-list",
            "--objects",
            "--all",
        ],
        None,
    )
    .unwrap();
    assert!(!objects.contains("secret/hidden.txt"));
    for oid in objects
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        let kind = run_git_capture(
            [
                "--git-dir",
                path_str(&view_git).unwrap(),
                "cat-file",
                "-t",
                oid,
            ],
            None,
        )
        .unwrap();
        if kind.trim() != "blob" {
            continue;
        }
        let blob = run_git_capture(
            [
                "--git-dir",
                path_str(&view_git).unwrap(),
                "cat-file",
                "-p",
                oid,
            ],
            None,
        )
        .unwrap();
        assert!(!blob.contains("denied"));
    }
    let allowed_blob_spec = format!("{}:src/allowed.bin", view.view.head());
    let blob = run_git_capture(
        [
            "--git-dir",
            path_str(&view_git).unwrap(),
            "cat-file",
            "-p",
            &allowed_blob_spec,
        ],
        None,
    )
    .unwrap();
    assert!(blob.contains("version https://crab.build/spec/v1"));
    assert!(!blob.contains("allowed source content"));

    assert!(
        store
            .head(&ObjectPath::from(format!(
                "{view_prefix}/.crab/xorbs/{}/{}",
                &source_xorb_hash.hex()[..2],
                source_xorb_hash.hex()
            )))
            .await
            .is_ok()
    );
    verify_crab_pointers_backed_by_view(&view_router, &view.lookup, std::slice::from_ref(&pointer))
        .await
        .unwrap();
    let cache = Arc::new(crab_cache::LocalCache::new(
        temp.path().join("view-read-cache"),
    ));
    let caching = CachingStore::new_with_local_cache(store, CacheConfig::default(), cache).unwrap();
    let lookup = view.lookup;
    let reader = crab_read::ReadRuntimeBuilder::new(caching, view_router, 2)
        .with_file_index_lookup(lookup.clone())
        .build()
        .unwrap();
    assert_eq!(
        reader
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap(),
        content
    );
    lookup.close().await.unwrap();
}

#[tokio::test]
async fn capsule_view_publication_is_readable_and_retry_safe() {
    let store = Store::new(Arc::new(InMemory::new()));
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    run_git(["init", "-b", "main", path_str(&work).unwrap()], None).unwrap();
    run_git(
        [
            "-C",
            path_str(&work).unwrap(),
            "config",
            "user.email",
            "view-test@example.com",
        ],
        None,
    )
    .unwrap();
    run_git(
        [
            "-C",
            path_str(&work).unwrap(),
            "config",
            "user.name",
            "View Test",
        ],
        None,
    )
    .unwrap();
    fs::write(work.join("allowed.txt"), b"visible").unwrap();
    run_git(["-C", path_str(&work).unwrap(), "add", "."], None).unwrap();
    run_git(
        ["-C", path_str(&work).unwrap(), "commit", "-m", "visible"],
        None,
    )
    .unwrap();
    let filtered_git = temp.path().join("filtered.git");
    run_git(
        [
            "clone",
            "--bare",
            path_str(&work).unwrap(),
            path_str(&filtered_git).unwrap(),
        ],
        None,
    )
    .unwrap();

    let repo_prefix = "org/repo/acl-views/v2/scope/view";
    let source_digest = "a".repeat(64);
    for _ in 0..2 {
        publish_filtered_capsule_view(
            "org/repo",
            repo_prefix,
            &source_digest,
            &store,
            &filtered_git,
            ViewCrabObjects {
                files: Vec::new(),
                xorbs: Vec::new(),
            },
            BTreeMap::new(),
        )
        .await
        .unwrap();
    }

    let source_url = format!("crab://bucket/{repo_prefix}");
    let scope = "c".repeat(64);
    let first = materialize_view_with_store(
        &source_url,
        &scope,
        &["allowed.txt".to_owned()],
        &[],
        store.clone(),
    )
    .await
    .unwrap();
    let second = materialize_view_with_store(
        &source_url,
        &scope,
        &["allowed.txt".to_owned()],
        &[],
        store.clone(),
    )
    .await
    .unwrap();
    assert!(!first.cache_hit && second.cache_hit);
    assert_eq!(first.repo_prefix, second.repo_prefix);
    verify_existing_view(&view_store_layout(&store, &second.repo_prefix))
        .await
        .unwrap();

    let router = view_store_layout(&store, repo_prefix);
    assert!(
        store.head(&router.layout_descriptor_path()).await.is_err(),
        "capsule view publication must not create legacy layout metadata"
    );
    verify_capsule_view_ready(&router, &source_digest)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_view(
        &router,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: u64::MAX,
            max_frontier_bytes: u64::MAX,
        },
    )
    .await
    .unwrap();
    let expected =
        run_git_capture(["-C", path_str(&work).unwrap(), "rev-parse", "HEAD"], None).unwrap();
    assert_eq!(
        view.refs().get("refs/heads/main").map(String::as_str),
        Some(expected.trim())
    );
    assert!(
        view.git_visibility_index()
            .await
            .unwrap()
            .contains_hex_in_ref("refs/heads/main", expected.trim())
    );
}
