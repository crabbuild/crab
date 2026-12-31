use super::*;

#[test]
fn positional_repo_and_paths_parse() {
    let args = ExportArgs::parse_from([
        "export",
        "crab://bucket/repo",
        "--to",
        "s3://bucket/out",
        "models/",
        "README.md",
    ]);
    let (repo, paths) = resolve_source_and_paths(&args).unwrap();
    assert_eq!(repo, "crab://bucket/repo");
    assert_eq!(paths, vec!["models/".to_owned(), "README.md".to_owned()]);
}

#[test]
fn from_flag_treats_positionals_as_paths() {
    let args = ExportArgs::parse_from([
        "export",
        "--from",
        "crab://bucket/repo",
        "--to",
        "s3://bucket/out",
        "models/",
    ]);
    let (repo, paths) = resolve_source_and_paths(&args).unwrap();
    assert_eq!(repo, "crab://bucket/repo");
    assert_eq!(paths, vec!["models/".to_owned()]);
}

#[test]
fn target_object_path_preserves_repo_path_under_prefix() {
    let path = target_object_path("exports/snap", "models/a.bin").unwrap();
    assert_eq!(path.as_ref(), "exports/snap/models/a.bin");
}

#[test]
fn target_object_path_rejects_escape() {
    let err = target_object_path("exports", "../secret").unwrap_err();
    assert!(err.to_string().contains(".."));
}

#[test]
fn jobs_must_be_positive() {
    let args = ExportArgs {
        inputs: vec![".".to_owned()],
        from: None,
        to: "file:///tmp/out".to_owned(),
        revision: None,
        include: Vec::new(),
        exclude: Vec::new(),
        cache_dir: None,
        jobs: Some(0),
        dry_run: false,
        force: false,
        quiet: false,
        json: false,
        jsonl: false,
    };
    let err = effective_jobs(&args, &Config::default()).unwrap_err();
    assert!(err.to_string().contains("--jobs"));
}

#[test]
fn raw_target_rejects_crab_url() {
    let err = parse_raw_target_url("crab://bucket/repo").unwrap_err();
    assert!(err.to_string().contains("raw object-storage URL"));
}

#[tokio::test(flavor = "multi_thread")]
async fn multipart_writer_uploads_exact_bytes() {
    use std::io::Write as _;
    use std::sync::Arc;

    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let path = ObjectPath::from("exports/large.bin");
    let upload = store.create_multipart_upload(&path).await.unwrap();
    let controller = MultipartUploadController::new(upload, path.clone());
    let mut writer = controller.writer();
    let bytes = vec![42u8; MULTIPART_PART_SIZE + 123];

    writer.write_all(&bytes).unwrap();
    controller.finish().await.unwrap();

    let (stored, _) = store.get_with_etag(&path).await.unwrap();
    assert_eq!(stored, Bytes::from(bytes));
}
