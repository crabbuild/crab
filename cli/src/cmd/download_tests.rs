use super::*;

fn args() -> DownloadArgs {
    DownloadArgs {
        repo: "repo".to_owned(),
        paths: vec!["models/".to_owned()],
        revision: None,
        include: Vec::new(),
        exclude: Vec::new(),
        cache_dir: None,
        local_dir: None,
        force_download: false,
        dry_run: false,
        max_workers: None,
        quiet: false,
        mode: OutputMode::Text,
    }
}

#[test]
fn selector_validation_requires_path_or_include() {
    let mut args = args();
    args.paths.clear();
    let err = validate_selector_args(&args).unwrap_err();
    assert!(err.to_string().contains("requires at least one"));
}

#[test]
fn normalize_repo_path_rejects_escape() {
    let err = normalize_repo_path("../secret").unwrap_err();
    assert!(err.to_string().contains("cannot contain '..'"));
}

#[test]
fn trailing_slash_selector_becomes_prefix() {
    let selectors = normalize_path_selectors(&[String::from("./models/")]).unwrap();
    assert_eq!(selectors.prefixes, vec!["models/"]);
    assert!(selectors.exact.is_empty());
}

#[test]
fn destination_preserves_repo_path_under_root() {
    let dest = destination_for(Path::new("/tmp/out"), "models/a.bin").unwrap();
    assert!(dest.ends_with("models/a.bin"));
}

#[test]
fn metadata_fresh_requires_matching_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"hello").unwrap();
    let entry = DownloadEntry {
        path: "a.txt".to_owned(),
        size: 5,
        kind: DownloadEntryKind::Git,
        content_hash: None,
    };
    let mut metadata = LocalDownloadMetadata {
        version: LOCAL_METADATA_VERSION,
        entries: BTreeMap::new(),
    };
    metadata.entries.insert(
        "a.txt".to_owned(),
        LocalMetadataEntry {
            repo: "repo".to_owned(),
            resolved_revision: "rev1".to_owned(),
            size: 5,
            kind: DownloadEntryKind::Git,
            content_hash: None,
        },
    );

    assert!(destination_is_fresh(
        &file, &entry, "repo", "rev1", true, &metadata,
    ));
    assert!(!destination_is_fresh(
        &file, &entry, "repo", "rev2", true, &metadata,
    ));
}
