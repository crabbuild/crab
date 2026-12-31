use super::*;

#[test]
fn pointer_candidates_and_download_metadata_share_the_full_blob_cutoff() {
    let mut bytes = Pointer {
        file_hash: [5; 32],
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    bytes.resize(crab_git::MAX_LFS_POINTER_SIZE, b'\n');
    assert!(
        Pointer::parse(&bytes[..MAX_POINTER_SIZE]).is_ok(),
        "a valid prefix must not classify the complete larger Git blob"
    );
    assert!(
        PointerCandidate::from_bytes("report.bin".into(), &bytes)
            .unwrap()
            .is_none()
    );
    let entry = classify_blob_bytes("report.bin", &bytes).unwrap();
    assert_eq!(entry.kind, DownloadEntryKind::Git);
    assert_eq!(entry.size, bytes.len() as u64);
}

#[test]
fn resolve_remote_rev_accepts_common_names_and_peels_tags() {
    let refs = std::collections::BTreeMap::from([
        ("refs/heads/main".to_owned(), "a".repeat(40)),
        ("refs/tags/v1".to_owned(), "b".repeat(40)),
    ]);
    let peeled_refs =
        std::collections::BTreeMap::from([("refs/tags/v1".to_owned(), "c".repeat(40))]);

    assert_eq!(
        resolve_remote_rev(&refs, &peeled_refs, "refs/heads/main", "HEAD"),
        Some("a".repeat(40))
    );
    assert_eq!(
        resolve_remote_rev(&refs, &peeled_refs, "refs/heads/main", "main"),
        Some("a".repeat(40))
    );
    assert_eq!(
        resolve_remote_rev(&refs, &peeled_refs, "refs/heads/main", "v1"),
        Some("c".repeat(40))
    );
}

#[test]
fn unborn_head_does_not_resolve_to_an_existing_tag() {
    let refs = std::collections::BTreeMap::from([("refs/tags/v1".into(), "a".repeat(40))]);
    assert_eq!(
        resolve_remote_rev(
            &refs,
            &std::collections::BTreeMap::new(),
            "refs/heads/unborn",
            "HEAD",
        ),
        None
    );
}

#[tokio::test]
async fn captured_literal_reports_keep_git_metadata_and_exact_download_bytes() {
    use crab_metadata::capsule_protocol::{PointerCatalog, fold_checkpoint_catalog};
    use crab_metadata::file_index_lookup::SharedFileIndexLookup;
    use std::sync::Arc;
    let _git = crate::test::git_repo::CleanGitEnvGuard::new();
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.name", "Read Test"],
        vec!["config", "user.email", "read@example.invalid"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let bytes = Pointer {
        file_hash: [7; 32],
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    std::fs::write(root.path().join("report.bin"), &bytes).unwrap();
    std::fs::write(root.path().join("README.md"), b"ordinary bytes").unwrap();
    for args in [
        vec!["add", "report.bin", "README.md"],
        vec![
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "literal report",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let counted = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let layout = crab_storage::StoreLayout::new(
        crab_storage::Store::new(counted.clone()),
        "read-test".into(),
    );
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_literal(
            crab_git::pointer_intent::blob_id(&bytes)
                .unwrap()
                .to_string(),
            bytes.len() as u64,
        )
        .unwrap();
    let folded = fold_checkpoint_catalog(&layout, None, &[catalog], 1024 * 1024)
        .await
        .unwrap()
        .unwrap();
    let lookup = SharedFileIndexLookup::for_pointer_catalog(
        layout.clone(),
        folded.lookup(&layout, 1024 * 1024).unwrap(),
    );
    lookup.capture_literal_blobs().await.unwrap();
    let reader = RepositoryReader::open(
        root.path().to_str().unwrap(),
        RepositoryOpenOptions {
            cache_dir: Some(root.path().join("cache")),
            config: Config::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await
    .unwrap();
    let snapshot = reader.snapshot(None).await.unwrap();
    assert!(snapshot.file_index_lookup.set(lookup.clone()).is_ok());
    let counts = counted.counts();
    let metadata = snapshot.entry_for_path("report.bin").await.unwrap();
    assert_eq!(
        metadata,
        DownloadEntry {
            path: "report.bin".into(),
            size: bytes.len() as u64,
            kind: DownloadEntryKind::Git,
            content_hash: None
        }
    );
    assert!(snapshot.list_entries().await.unwrap().contains(&metadata));
    let dest = root.path().join("downloaded");
    snapshot
        .download_to_path("report.bin", &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), bytes);
    assert_eq!(counted.counts(), counts);
    lookup.close().await.unwrap();
}

#[test]
fn classify_empty_blob_as_git_file() {
    let entry = classify_blob_bytes("empty.txt", b"").expect("classify");
    assert_eq!(entry.kind, DownloadEntryKind::Git);
    assert_eq!(entry.size, 0);
}
