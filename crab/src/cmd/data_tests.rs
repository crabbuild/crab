use super::*;
use bytes::Bytes;
use object_store::ObjectStoreExt;
use tempfile::TempDir;

#[test]
fn object_store_import_streams_and_verifies_payload() {
    let store = object_store::memory::InMemory::new();
    crate::cmd::lfs::block_on_runtime(async {
        store
            .put(
                &ObjectPath::from("data/sample.bin"),
                Bytes::from_static(b"object-store-data").into(),
            )
            .await
            .map_err(CrabError::Storage)
    })
    .unwrap();
    let temp = TempDir::new().unwrap();
    let destination = temp.path().join("sample.bin");
    let (_, size, validator) = fetch_object_store_object(
        Box::new(store),
        ObjectPath::from("data/sample.bin"),
        destination.clone(),
    )
    .unwrap();
    assert_eq!(size, b"object-store-data".len() as u64);
    assert!(validator.is_some());
    assert_eq!(fs::read(destination).unwrap(), b"object-store-data");
}

#[test]
fn sqlite_import_writes_verified_jsonl_and_descriptor() {
    let temp = TempDir::new().unwrap();
    let database = temp.path().join("source.db");
    let connection = Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "create table samples (id integer, label text, blob blob);
                 insert into samples values (2, 'two', x'0102');
                 insert into samples values (1, 'one', null);",
        )
        .unwrap();
    drop(connection);

    run_import_db(
        temp.path(),
        &DataImportDbArgs {
            connector: "sqlite".to_owned(),
            database,
            query: "select id, label, blob from samples order by id".to_owned(),
            output: PathBuf::from("data/samples.jsonl"),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(temp.path().join("data/samples.jsonl")).unwrap(),
        "{\"blob\":null,\"id\":1,\"label\":\"one\"}\n\
             {\"blob\":{\"$binary_base64\":\"AQI=\"},\"id\":2,\"label\":\"two\"}\n"
    );
    let descriptors = load_descriptors(temp.path()).unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].kind, "sqlite");
    assert_eq!(
        descriptors[0].metadata.get("query").map(String::as_str),
        Some("select id, label, blob from samples order by id")
    );
}

#[test]
fn sqlite_update_refreshes_snapshot_without_changing_query_identity() {
    let temp = TempDir::new().unwrap();
    let database = temp.path().join("source.db");
    let connection = Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "create table samples (id integer, label text);
                 insert into samples values (1, 'one');",
        )
        .unwrap();
    drop(connection);

    let args = DataImportDbArgs {
        connector: "sqlite".to_owned(),
        database: database.clone(),
        query: "select id, label from samples order by id".to_owned(),
        output: PathBuf::from("data/samples.jsonl"),
        json: false,
        jsonl: false,
    };
    run_import_db(temp.path(), &args).unwrap();
    let before = load_descriptors(temp.path()).unwrap().pop().unwrap();

    let connection = Connection::open(&database).unwrap();
    connection
        .execute("insert into samples values (2, 'two')", [])
        .unwrap();
    drop(connection);

    run_update(
        temp.path(),
        &DataUpdateArgs {
            target: "data/samples.jsonl".to_owned(),
            dry_run: false,
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    let after = load_descriptors(temp.path()).unwrap().pop().unwrap();
    assert_eq!(after.revision, before.revision);
    assert_ne!(after.content_hash, before.content_hash);
    assert_eq!(
        fs::read_to_string(temp.path().join("data/samples.jsonl")).unwrap(),
        "{\"id\":1,\"label\":\"one\"}\n{\"id\":2,\"label\":\"two\"}\n"
    );
}

#[test]
fn redact_url_drops_secret_query_fields() {
    let url = url::Url::parse("https://user:pass@example.test/a?token=secret&rev=1").unwrap();
    let redacted = redact_url(&url);
    assert_eq!(redacted, "https://example.test/a?rev=1");
}

#[test]
fn import_url_rejects_embedded_credentials_before_network_or_write() {
    let url = url::Url::parse("https://example.test/model?token=secret").unwrap();
    assert!(url_has_embedded_secret(&url));
    let temp = TempDir::new().unwrap();
    let args = DataImportUrlArgs {
        url: url.to_string(),
        output: PathBuf::from("model.bin"),
        json: false,
        jsonl: false,
    };
    let error = run_import_url(temp.path(), &args).unwrap_err();
    assert!(matches!(
        error,
        CrabError::Configuration { key, .. }
            if key == "data_import_url_credentials_unsupported"
    ));
    assert!(!temp.path().join("model.bin").exists());
}

#[test]
fn import_file_url_reports_missing_source_before_replacement() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("missing.bin");
    let args = DataImportUrlArgs {
        url: url::Url::from_file_path(&source).unwrap().to_string(),
        output: PathBuf::from("model.bin"),
        json: false,
        jsonl: false,
    };
    let error = run_import_url(temp.path(), &args).unwrap_err();
    assert!(matches!(
        error,
        CrabError::Configuration { key, .. }
            if key == "data_import_source_missing"
    ));
    assert!(!temp.path().join("model.bin").exists());
}

#[test]
fn source_import_rejects_traversal_before_writing() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("source");
    fs::write(&source, b"payload").unwrap();
    let args = DataImportArgs {
        source,
        path: None,
        output: PathBuf::from("../escape"),
        rev: None,
        json: false,
        jsonl: false,
    };
    assert!(run_import(temp.path(), &args).is_err());
    assert!(!temp.path().join("../escape").exists());
}

#[test]
fn list_defaults_to_the_worktree_root() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("data.txt"), b"payload").unwrap();
    run_list(
        temp.path(),
        &DataListArgs {
            path: None,
            rev: None,
            recursive: true,
            json: true,
            jsonl: false,
        },
    )
    .unwrap();
}

#[test]
fn list_root_returns_children_without_recursive_directory_placeholder() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("data.txt"), b"payload").unwrap();
    fs::create_dir_all(temp.path().join("nested")).unwrap();
    fs::write(temp.path().join("nested/value.txt"), b"value").unwrap();

    let source_ids = BTreeMap::new();
    let mut entries = Vec::new();
    collect_entries(
        temp.path(),
        Path::new("."),
        false,
        &source_ids,
        &mut entries,
    )
    .unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.path.as_str()))
            .collect::<Vec<_>>(),
        vec![("file", "data.txt"), ("directory", "nested")]
    );
}

#[test]
fn local_import_update_and_status_preserve_descriptor_identity() {
    let root = TempDir::new().unwrap();
    let source_root = TempDir::new().unwrap();
    let source = source_root.path().join("dataset.txt");
    fs::write(&source, b"v1").unwrap();
    run_import(
        root.path(),
        &DataImportArgs {
            source: source_root.path().to_owned(),
            path: Some(PathBuf::from("dataset.txt")),
            output: PathBuf::from("data/dataset.txt"),
            rev: None,
            json: false,
            jsonl: false,
        },
    )
    .unwrap();
    let descriptor = find_descriptor(root.path(), "data/dataset.txt").unwrap();
    assert_eq!(
        fs::read(root.path().join("data/dataset.txt")).unwrap(),
        b"v1"
    );
    fs::write(&source, b"v2").unwrap();
    run_update(
        root.path(),
        &DataUpdateArgs {
            target: descriptor.id.clone(),
            dry_run: false,
            json: false,
            jsonl: false,
        },
    )
    .unwrap();
    assert_eq!(
        fs::read(root.path().join("data/dataset.txt")).unwrap(),
        b"v2"
    );
    let updated = find_descriptor(root.path(), &descriptor.id).unwrap();
    assert_eq!(updated.id, descriptor.id);
    run_status(
        root.path(),
        &DataStatusArgs {
            target: Some(descriptor.id),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    let status = status_entry(root.path(), updated);
    assert_eq!(status.kind, "source:up-to-date");
    assert_eq!(status.dimensions.get("workspace"), Some(&"up-to-date"));
    assert_eq!(status.dimensions.get("descriptor"), Some(&"present"));
    assert_eq!(status.dimensions.get("lock"), Some(&"unlocked"));
    assert_eq!(status.dimensions.get("source"), Some(&"not-checked"));
    assert_eq!(status.dimensions.get("remote"), Some(&"not-checked"));
    assert_eq!(status.dimensions.get("cache"), Some(&"not-managed"));
}

fn git_fixture() -> TempDir {
    let repository = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repository.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git command failed: {args:?}");
    };
    run(&["init", "--quiet"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Crab Test"]);
    repository
}

#[test]
fn data_commands_resolve_the_worktree_root_from_nested_directories() {
    let repository = git_fixture();
    let nested = repository.path().join("src").join("deep");
    fs::create_dir_all(&nested).unwrap();

    assert_eq!(
        resolve_data_root(&nested).unwrap(),
        repository.path().canonicalize().unwrap()
    );
}

fn commit_fixture(repository: &TempDir) -> String {
    let status = Command::new("git")
        .current_dir(repository.path())
        .args(["add", "."])
        .status()
        .unwrap();
    assert!(status.success());
    let status = Command::new("git")
        .current_dir(repository.path())
        .args(["commit", "--quiet", "-m", "fixture"])
        .status()
        .unwrap();
    assert!(status.success());
    resolve_git_revision(repository.path(), "HEAD").unwrap()
}

#[test]
fn list_git_revision_resolves_tree_and_file_paths() {
    let repository = git_fixture();
    fs::write(repository.path().join("root.txt"), b"root").unwrap();
    fs::create_dir_all(repository.path().join("nested")).unwrap();
    fs::write(repository.path().join("nested/value.txt"), b"value").unwrap();
    let commit = commit_fixture(&repository);

    let root_entries = collect_git_entries(
        repository.path(),
        &commit,
        Path::new("."),
        false,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        root_entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.path.as_str()))
            .collect::<Vec<_>>(),
        vec![("directory", "nested"), ("file", "root.txt")]
    );

    let nested_entries = collect_git_entries(
        repository.path(),
        &commit,
        Path::new("nested"),
        false,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(nested_entries[0].path, "nested/value.txt");

    let file_entries = collect_git_entries(
        repository.path(),
        &commit,
        Path::new("root.txt"),
        false,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(file_entries[0].path, "root.txt");
}

#[test]
fn import_git_revision_locks_commit_and_preserves_mode() {
    let root = TempDir::new().unwrap();
    let repository = git_fixture();
    let source = repository.path().join("bin/run.sh");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, b"#!/bin/sh\necho ok\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let commit = commit_fixture(&repository);
    run_import(
        root.path(),
        &DataImportArgs {
            source: repository.path().to_owned(),
            path: Some(PathBuf::from("bin/run.sh")),
            output: PathBuf::from("data/run.sh"),
            rev: Some("HEAD".to_owned()),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();
    let descriptor = find_descriptor(root.path(), "data/run.sh").unwrap();
    assert_eq!(descriptor.revision.as_deref(), Some(commit.as_str()));
    assert_eq!(
        descriptor.metadata.get("source_path").map(String::as_str),
        Some("bin/run.sh")
    );
    assert_eq!(
        descriptor
            .metadata
            .get("requested_revision")
            .map(String::as_str),
        Some("HEAD")
    );
    assert_eq!(
        fs::read(root.path().join("data/run.sh")).unwrap(),
        b"#!/bin/sh\necho ok\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(root.path().join("data/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0o111
        );
    }
}

#[test]
fn import_git_revision_directory_materializes_tree_and_modes() {
    let root = TempDir::new().unwrap();
    let repository = git_fixture();
    let dataset = repository.path().join("dataset");
    let executable = dataset.join("bin/run.sh");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(dataset.join("README.md"), b"dataset\n").unwrap();
    fs::write(&executable, b"#!/bin/sh\necho ok\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let commit = commit_fixture(&repository);

    run_import(
        root.path(),
        &DataImportArgs {
            source: repository.path().to_owned(),
            path: Some(PathBuf::from("dataset")),
            output: PathBuf::from("data/dataset"),
            rev: Some("HEAD".to_owned()),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    let descriptor = find_descriptor(root.path(), "data/dataset").unwrap();
    assert_eq!(descriptor.revision.as_deref(), Some(commit.as_str()));
    assert_eq!(
        descriptor.metadata.get("source_path").map(String::as_str),
        Some("dataset")
    );
    assert_eq!(
        fs::read(root.path().join("data/dataset/README.md")).unwrap(),
        b"dataset\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(root.path().join("data/dataset/bin/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0o111
        );
    }

    fs::write(dataset.join("new.txt"), b"new\n").unwrap();
    commit_fixture(&repository);
    run_update(
        root.path(),
        &DataUpdateArgs {
            target: "data/dataset".to_owned(),
            dry_run: false,
            json: false,
            jsonl: false,
        },
    )
    .unwrap();
    assert_eq!(
        fs::read(root.path().join("data/dataset/new.txt")).unwrap(),
        b"new\n"
    );
}

#[test]
fn import_git_revision_defaults_to_repository_tree() {
    let root = TempDir::new().unwrap();
    let repository = git_fixture();
    fs::create_dir_all(repository.path().join("nested")).unwrap();
    fs::write(repository.path().join("nested/value.txt"), b"value").unwrap();
    commit_fixture(&repository);

    run_import(
        root.path(),
        &DataImportArgs {
            source: repository.path().to_owned(),
            path: None,
            output: PathBuf::from("data/repository"),
            rev: Some("HEAD".to_owned()),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    assert_eq!(
        fs::read(root.path().join("data/repository/nested/value.txt")).unwrap(),
        b"value"
    );
}

#[test]
fn update_git_revision_follows_requested_ref_and_relocks_commit() {
    let root = TempDir::new().unwrap();
    let repository = git_fixture();
    let source = repository.path().join("data.txt");
    fs::write(&source, b"v1").unwrap();
    let first_commit = commit_fixture(&repository);
    run_import(
        root.path(),
        &DataImportArgs {
            source: repository.path().to_owned(),
            path: Some(PathBuf::from("data.txt")),
            output: PathBuf::from("data/data.txt"),
            rev: Some("HEAD".to_owned()),
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    fs::write(&source, b"v2").unwrap();
    let second_commit = commit_fixture(&repository);
    run_update(
        root.path(),
        &DataUpdateArgs {
            target: "data/data.txt".to_owned(),
            dry_run: false,
            json: false,
            jsonl: false,
        },
    )
    .unwrap();

    assert_eq!(fs::read(root.path().join("data/data.txt")).unwrap(), b"v2");
    let descriptor = find_descriptor(root.path(), "data/data.txt").unwrap();
    assert_eq!(descriptor.revision.as_deref(), Some(second_commit.as_str()));
    assert_ne!(descriptor.revision.as_deref(), Some(first_commit.as_str()));
    assert_eq!(
        descriptor
            .metadata
            .get("requested_revision")
            .map(String::as_str),
        Some("HEAD")
    );
}
