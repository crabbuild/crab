use super::*;
use std::sync::atomic::Ordering;

#[test]
fn url_hash_rejects_multibyte_pinned_digest() {
    for value in [
        format!("€{}", "0".repeat(61)),
        format!("0é{}", "0".repeat(61)),
    ] {
        let dep = Dep::Url {
            url: "https://example.com/data.bin".to_owned(),
            digest: Some(format!("b3:{value}")),
        };
        assert!(matches!(
            dep.url_hash(),
            Err(CrabError::Configuration { .. })
        ));
    }
}

#[test]
fn cached_hash_rejects_multibyte_digest() {
    assert!(parse_b3_digest(&format!("b3:€{}", "0".repeat(61))).is_none());
}

#[test]
fn url_hash_accepts_pinned_b3_digest() {
    let dep = Dep::Url {
        url: "https://example.com/data.bin".to_owned(),
        digest: Some(format!("b3:{}", "ab".repeat(32))),
    };
    let (key, digest) = dep.url_hash().unwrap().unwrap();
    assert_eq!(key, "https://example.com/data.bin");
    assert_eq!(digest, [0xab; 32]);
}

#[test]
fn url_hash_rejects_non_b3_digest() {
    let sha = Dep::Url {
        url: "https://example.com/data.bin".to_owned(),
        digest: Some(format!("sha256:{}", "ab".repeat(32))),
    };
    assert!(matches!(
        sha.url_hash().unwrap_err(),
        CrabError::Configuration { .. }
    ));
}

#[test]
fn url_hash_fetches_unpinned_http_body() {
    let url = test_support::serve_http_body_once(b"live-url-body");
    let dep = Dep::Url {
        url: url.clone(),
        digest: None,
    };

    let (key, digest) = dep.url_hash().unwrap().unwrap();
    assert_eq!(key, url);
    assert_eq!(digest, *blake3::hash(b"live-url-body").as_bytes());
}

#[test]
fn url_hash_reuses_validator_index_without_get_body() {
    let (url, requests) = test_support::serve_http_body_with_etag(b"indexed", 3);
    let temp = tempfile::tempdir().unwrap();
    let index_path = temp.path().join(".crab/workflow/external-hashes.json");
    let dep = Dep::Url { url, digest: None };
    let first = dep
        .url_hash_with_remote_aliases_and_index(&BTreeMap::new(), Some(&index_path))
        .unwrap()
        .unwrap()
        .1;
    let second = dep
        .url_hash_with_remote_aliases_and_index(&BTreeMap::new(), Some(&index_path))
        .unwrap()
        .unwrap()
        .1;
    assert_eq!(first, second);
    assert_eq!(requests.load(Ordering::SeqCst), 3);
}

#[test]
fn url_hash_expands_remote_alias_to_backing_url() {
    let base_url = test_support::serve_http_body_once(b"remote-alias-body");
    let base_url = base_url.trim_end_matches("data.bin").to_owned();
    let dep = Dep::Url {
        url: "remote://datasets/raw.csv".to_owned(),
        digest: None,
    };
    let aliases = BTreeMap::from([("datasets".to_owned(), base_url)]);

    let (key, digest) = dep.url_hash_with_remote_aliases(&aliases).unwrap().unwrap();

    assert_eq!(key, "remote://datasets/raw.csv");
    assert_eq!(digest, *blake3::hash(b"remote-alias-body").as_bytes());
}

#[test]
fn url_hash_reports_missing_remote_alias_config() {
    let dep = Dep::Url {
        url: "remote://datasets/raw.csv".to_owned(),
        digest: None,
    };

    match dep
        .url_hash_with_remote_aliases(&BTreeMap::new())
        .unwrap_err()
    {
        CrabError::Configuration { key, origin } => {
            assert_eq!(key, "workflow.remotes.datasets");
            assert!(origin.contains("remote://datasets/raw.csv"));
        }
        other => panic!("wrong error: {other:?}"),
    }
}

#[test]
fn url_hash_expands_remote_alias_to_absolute_local_path() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("raw.csv"), b"local-alias-body").unwrap();
    let dep = Dep::Url {
        url: "remote://datasets/raw.csv".to_owned(),
        digest: None,
    };
    let aliases = BTreeMap::from([(
        "datasets".to_owned(),
        tmp.path().to_string_lossy().into_owned(),
    )]);

    let (key, digest) = dep.url_hash_with_remote_aliases(&aliases).unwrap().unwrap();

    assert_eq!(key, "remote://datasets/raw.csv");
    assert_eq!(digest, *blake3::hash(b"local-alias-body").as_bytes());
}

#[test]
fn url_hash_hashes_file_url_body() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("data.bin");
    std::fs::write(&path, b"file-url-body").unwrap();
    let url = url::Url::from_file_path(&path).unwrap().to_string();
    let dep = Dep::Url {
        url: url.clone(),
        digest: None,
    };

    let (key, digest) = dep.url_hash().unwrap().unwrap();
    assert_eq!(key, url);
    assert_eq!(digest, *blake3::hash(b"file-url-body").as_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn object_store_url_hash_hashes_object_body() {
    let store = object_store::memory::InMemory::new();
    let location = ObjectPath::from("data.bin");
    store
        .put(&location, object_store::PutPayload::from("object-body"))
        .await
        .unwrap();

    let digest = hash_object_store_location(
        &store,
        &location,
        None,
        "memory",
        "memory://data.bin",
        "test",
    )
    .await
    .expect("object store object should hash");

    assert_eq!(digest, *blake3::hash(b"object-body").as_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn object_store_url_hash_hashes_prefix_manifest() {
    let store = object_store::memory::InMemory::new();
    store
        .put(
            &ObjectPath::from("dataset/a.txt"),
            object_store::PutPayload::from("a"),
        )
        .await
        .unwrap();
    store
        .put(
            &ObjectPath::from("dataset/nested/b.txt"),
            object_store::PutPayload::from("b"),
        )
        .await
        .unwrap();
    store
        .put(
            &ObjectPath::from("dataset-neighbor.txt"),
            object_store::PutPayload::from("nope"),
        )
        .await
        .unwrap();
    let expected = crate::hasher::hash_tree_entries(&[
        crate::hasher::TreeEntry {
            path: PathBuf::from("a.txt"),
            kind: crate::hasher::TreeEntryKind::File,
            file_hash: *blake3::hash(b"a").as_bytes(),
            size: 1,
            mode: 0o644,
        },
        crate::hasher::TreeEntry {
            path: PathBuf::from("nested/b.txt"),
            kind: crate::hasher::TreeEntryKind::File,
            file_hash: *blake3::hash(b"b").as_bytes(),
            size: 1,
            mode: 0o644,
        },
    ]);

    let digest = hash_object_store_location(
        &store,
        &ObjectPath::from("dataset"),
        None,
        "memory",
        "memory://dataset",
        "test",
    )
    .await
    .expect("object store prefix should hash");

    assert_eq!(digest, expected);
}

#[test]
fn url_hash_rejects_unpinned_non_http_scheme() {
    for scheme in [
        "ssh", "sftp", "hdfs", "webhdfs", "webdav", "webdavs", "gdrive", "oss",
    ] {
        let dep = Dep::Url {
            url: format!("{scheme}://example.com/data.bin"),
            digest: None,
        };
        assert!(matches!(
            dep.url_hash().unwrap_err(),
            CrabError::StageRemoteExecutionUnsupported
        ));
    }
}

#[test]
fn provider_validation_rejects_unsupported_scheme_before_execution() {
    let error = validate_url_provider(
        "sftp://example.com/data.bin",
        &BTreeMap::new(),
        "stage 'train' dependency",
    )
    .unwrap_err();
    assert!(matches!(
        error,
        CrabError::Configuration { key, .. }
            if key == "workflow.external_provider_unsupported"
    ));
    validate_url_provider(
        "https://example.com/data.bin",
        &BTreeMap::new(),
        "dependency",
    )
    .unwrap();
    let error = validate_url_provider(
        "https://example.com/data.bin?token=secret",
        &BTreeMap::new(),
        "dependency",
    )
    .unwrap_err();
    assert!(matches!(
        error,
        CrabError::Configuration { key, .. }
            if key == "workflow.external_provider_credentials"
    ));
}

#[test]
fn provider_errors_do_not_echo_remote_alias_credentials() {
    let error = expand_remote_alias_url(
        "remote://user:secret@example/path",
        &BTreeMap::new(),
        "dependency",
    )
    .expect_err("credential-bearing aliases must fail closed");
    let rendered = error.to_string();
    assert!(!rendered.contains("secret"));
    assert!(!rendered.contains("user"));
}
