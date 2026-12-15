use super::*;

use std::fs;

use bytes::Bytes;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStoreExt, PutPayload};
use tempfile::TempDir;

fn write_file(root: &StdPath, rel: &str, contents: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, contents).unwrap();
}

async fn seed_object(store: &Arc<dyn ObjectStore>, key: &str, body: &[u8]) {
    store
        .put(
            &ObjectPath::from(key.to_owned()),
            PutPayload::from(Bytes::copy_from_slice(body)),
        )
        .await
        .unwrap();
}

// --- LocalVersionedList: sample ---

#[tokio::test]
async fn local_sample_reports_unique_keys_and_non_versioned() {
    // Three distinct files → three records, non-versioned. Local
    // trees never surface delete markers or duplicate versions,
    // so `is_versioned` must stay false regardless of tree shape.
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "a.txt", b"alpha");
    write_file(tmp.path(), "nested/b.txt", b"beta");
    write_file(tmp.path(), "nested/c.txt", b"gamma");

    let list = LocalVersionedList::new(tmp.path().to_path_buf());
    let sample = list.sample(1000).await.unwrap();

    assert_eq!(sample.total_versions, 3);
    assert_eq!(sample.unique_keys, 3);
    assert!(!sample.has_delete_markers);
    assert!(!sample.is_versioned());

    let mut keys: Vec<String> = sample.records.iter().map(|r| r.key.clone()).collect();
    keys.sort();
    assert_eq!(keys, vec!["a.txt", "nested/b.txt", "nested/c.txt"]);
}

#[tokio::test]
async fn local_sample_caps_at_limit() {
    // Sample limit must bound the record count even when more
    // files exist — the detect stage passes 1 000 and doesn't
    // want to wait for a million-file walk to finish.
    let tmp = TempDir::new().unwrap();
    for i in 0..10 {
        write_file(tmp.path(), &format!("f{i:02}.bin"), b"x");
    }

    let list = LocalVersionedList::new(tmp.path().to_path_buf());
    let sample = list.sample(3).await.unwrap();

    assert_eq!(sample.records.len(), 3);
    assert_eq!(sample.total_versions, 3);
    assert_eq!(sample.unique_keys, 3);
}

// --- LocalVersionedList: enumerate ---

#[tokio::test]
async fn local_enumerate_walks_the_whole_tree() {
    // Every file reachable under `root` must appear exactly
    // once in the callback stream. Order is
    // implementation-defined, so the assertion sorts.
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "top.txt", b"1");
    write_file(tmp.path(), "dir/a.txt", b"2");
    write_file(tmp.path(), "dir/sub/b.txt", b"3");

    let list = LocalVersionedList::new(tmp.path().to_path_buf());
    let mut got: Vec<String> = Vec::new();
    list.enumerate(None, None, &mut |rec| {
        got.push(rec.key);
        Ok(())
    })
    .await
    .unwrap();

    got.sort();
    assert_eq!(got, vec!["dir/a.txt", "dir/sub/b.txt", "top.txt"]);
}

#[tokio::test]
async fn local_enumerate_honors_since_and_until_bounds() {
    // Time bounds filter records whose last_modified falls
    // outside the window. The filter is client-side for the
    // local backend, but the invariant matches the cloud
    // backends' contract.
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "a.txt", b"aa");
    write_file(tmp.path(), "b.txt", b"bb");
    let list = LocalVersionedList::new(tmp.path().to_path_buf());

    // Absurdly-high `since`: nothing survives.
    let mut count = 0;
    list.enumerate(Some(i64::MAX), None, &mut |_| {
        count += 1;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(count, 0);

    // Absurdly-low `until`: also nothing (0 sits before epoch
    // for our synthetic case only if mtimes are positive —
    // they are by construction).
    let mut count = 0;
    list.enumerate(None, Some(-1), &mut |_| {
        count += 1;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn local_enumerate_callback_error_short_circuits() {
    // A callback returning `Err(_)` must stop the walk and
    // surface the exact error to the caller — the enumerate
    // stage uses this to propagate cancellation and per-entry
    // failures without draining the remainder of the tree.
    let tmp = TempDir::new().unwrap();
    for i in 0..5 {
        write_file(tmp.path(), &format!("f{i}.bin"), b"x");
    }

    let list = LocalVersionedList::new(tmp.path().to_path_buf());
    let mut seen = 0;
    let err = list
        .enumerate(None, None, &mut |_| {
            seen += 1;
            if seen >= 2 {
                Err(CrabError::Cancelled)
            } else {
                Ok(())
            }
        })
        .await
        .expect_err("callback error must surface");
    assert!(matches!(err, CrabError::Cancelled));
    assert_eq!(seen, 2, "walker should stop on the erroring call");
}

// --- LocalVersionedList: enumerate_at ---

#[tokio::test]
async fn local_enumerate_at_returns_live_state() {
    // Local filesystems have no history — `enumerate_at`
    // matches the tree's current contents regardless of the
    // requested timestamp.
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "x.txt", b"x");
    write_file(tmp.path(), "y.txt", b"y");

    let list = LocalVersionedList::new(tmp.path().to_path_buf());
    let mut keys: Vec<String> = Vec::new();
    list.enumerate_at(1_700_000_000, &mut |rec| {
        keys.push(rec.key);
        Ok(())
    })
    .await
    .unwrap();

    keys.sort();
    assert_eq!(keys, vec!["x.txt", "y.txt"]);
}

#[tokio::test]
async fn local_missing_root_is_not_found() {
    // A root that doesn't exist surfaces as NotFound so callers
    // can distinguish "bad path" from "permissions" / "I/O".
    let list = LocalVersionedList::new(PathBuf::from("/definitely/not/here/crab-test"));
    let err = list.sample(10).await.expect_err("missing root");
    assert!(
        matches!(err, CrabError::NotFound { .. }),
        "expected NotFound, got {err:?}"
    );
}

#[tokio::test]
async fn flat_object_store_list_emits_source_prefix_relative_keys() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    seed_object(&store, "data/a.bin", b"a").await;
    seed_object(&store, "data/nested/b.bin", b"b").await;
    seed_object(&store, "data-v2/skip.bin", b"skip").await;

    let list = FlatObjectStoreList::new(store, "data");
    let mut keys = Vec::new();
    list.enumerate(None, None, &mut |record| {
        keys.push(record.key);
        Ok(())
    })
    .await
    .unwrap();

    keys.sort();
    assert_eq!(keys, vec!["a.bin", "nested/b.bin"]);
}

#[tokio::test]
async fn flat_object_store_sample_is_non_versioned_and_capped() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    for i in 0..5 {
        seed_object(&store, &format!("source/f{i}.bin"), b"x").await;
    }

    let list = FlatObjectStoreList::new(store, "source/");
    let sample = list.sample(3).await.unwrap();

    assert_eq!(sample.total_versions, 3);
    assert_eq!(sample.unique_keys, 3);
    assert!(!sample.has_delete_markers);
    assert!(!sample.is_versioned());
    assert!(
        sample
            .records
            .iter()
            .all(|record| record.version_id.is_empty())
    );
}

// --- VersionSample: detection rule ---

#[test]
fn sample_is_versioned_when_duplicates_or_delete_markers() {
    // Detection truth table: either condition flips the bit.
    let flat = VersionSample {
        total_versions: 3,
        unique_keys: 3,
        has_delete_markers: false,
        records: vec![],
    };
    assert!(!flat.is_versioned());

    let with_dupes = VersionSample {
        total_versions: 5,
        unique_keys: 3,
        has_delete_markers: false,
        records: vec![],
    };
    assert!(with_dupes.is_versioned());

    let with_tombstones = VersionSample {
        total_versions: 3,
        unique_keys: 3,
        has_delete_markers: true,
        records: vec![],
    };
    assert!(with_tombstones.is_versioned());
}

// Provider-backed history lists.

#[cfg(not(feature = "tier-s3"))]
#[tokio::test]
async fn s3_stub_returns_internal_error() {
    let list = S3VersionedList::new("my-bucket", "prefix/");
    let err = list.sample(10).await.expect_err("stub must error");
    match err {
        CrabError::Internal(msg) => assert!(
            msg.contains("aws-sdk-s3"),
            "expected aws-sdk-s3 hint in message, got {msg:?}"
        ),
        other => panic!("expected Internal, got {other:?}"),
    }
}

#[test]
fn object_relative_key_strips_only_directory_prefix() {
    assert_eq!(
        object_relative_key("prefix/data", "prefix/data/file.bin"),
        Some("file.bin".to_owned())
    );
    assert_eq!(
        object_relative_key("prefix/data", "prefix/data-namesake/file.bin"),
        None
    );
    assert_eq!(
        object_relative_key("", "top.bin"),
        Some("top.bin".to_owned())
    );
    assert_eq!(object_relative_key("", ""), None);
}

#[cfg(feature = "tier-s3")]
#[test]
fn s3_object_version_record_maps_sdk_fields() {
    let version = aws_sdk_s3::types::ObjectVersion::builder()
        .key("prefix/file.bin")
        .version_id("v2")
        .size(42)
        .e_tag("\"abc\"")
        .last_modified(aws_sdk_s3::primitives::DateTime::from_secs(1_700_000_000))
        .build();

    let record = s3_object_version_record("prefix", &version)
        .unwrap()
        .expect("record should be inside prefix");

    assert_eq!(
        record,
        VersionRecord {
            key: "file.bin".to_owned(),
            version_id: "v2".to_owned(),
            size: 42,
            etag: Some("\"abc\"".to_owned()),
            last_modified: 1_700_000_000,
            is_delete_marker: false,
        }
    );
}

#[cfg(feature = "tier-s3")]
#[test]
fn s3_delete_marker_record_maps_delete_marker() {
    let marker = aws_sdk_s3::types::DeleteMarkerEntry::builder()
        .key("prefix/deleted.bin")
        .version_id("delete-v1")
        .last_modified(aws_sdk_s3::primitives::DateTime::from_secs(1_700_000_010))
        .build();

    let record = s3_delete_marker_record("prefix", &marker)
        .unwrap()
        .expect("record should be inside prefix");

    assert_eq!(
        record,
        VersionRecord {
            key: "deleted.bin".to_owned(),
            version_id: "delete-v1".to_owned(),
            size: 0,
            etag: None,
            last_modified: 1_700_000_010,
            is_delete_marker: true,
        }
    );
}

#[test]
fn snapshot_records_at_uses_latest_visible_non_delete_version() {
    let records = vec![
        VersionRecord {
            key: "a.bin".to_owned(),
            version_id: "a-old".to_owned(),
            size: 1,
            etag: None,
            last_modified: 10,
            is_delete_marker: false,
        },
        VersionRecord {
            key: "a.bin".to_owned(),
            version_id: "a-delete".to_owned(),
            size: 0,
            etag: None,
            last_modified: 20,
            is_delete_marker: true,
        },
        VersionRecord {
            key: "a.bin".to_owned(),
            version_id: "a-future".to_owned(),
            size: 3,
            etag: None,
            last_modified: 30,
            is_delete_marker: false,
        },
        VersionRecord {
            key: "b.bin".to_owned(),
            version_id: "b-live".to_owned(),
            size: 4,
            etag: None,
            last_modified: 15,
            is_delete_marker: false,
        },
    ];

    let snapshot = snapshot_records_at(records, 25);

    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].key, "b.bin");
    assert_eq!(snapshot[0].version_id, "b-live");
}

#[cfg(feature = "tier-gcs")]
#[test]
fn gcs_object_record_maps_generation_and_delete_time() {
    let object: google_cloud_storage::http::objects::Object =
        serde_json::from_value(serde_json::json!({
            "selfLink": "https://storage.googleapis.com/storage/v1/b/my-bucket/o/prefix%2Ffile.bin",
            "mediaLink": "https://storage.googleapis.com/download/storage/v1/b/my-bucket/o/prefix%2Ffile.bin",
            "bucket": "my-bucket",
            "name": "prefix/file.bin",
            "id": "my-bucket/prefix/file.bin/123",
            "generation": "123",
            "metageneration": "1",
            "size": "42",
            "etag": "etag-value",
            "timeCreated": "2023-11-14T22:13:20Z",
            "timeDeleted": "2023-11-14T22:15:00Z"
        }))
        .unwrap();

    let records = gcs_records_from_object("prefix", &object).unwrap();

    assert_eq!(
        records,
        vec![
            VersionRecord {
                key: "file.bin".to_owned(),
                version_id: "123".to_owned(),
                size: 42,
                etag: Some("etag-value".to_owned()),
                last_modified: 1_700_000_000,
                is_delete_marker: false,
            },
            VersionRecord {
                key: "file.bin".to_owned(),
                version_id: "123#delete".to_owned(),
                size: 0,
                etag: None,
                last_modified: 1_700_000_100,
                is_delete_marker: true,
            },
        ]
    );
}

#[cfg(not(feature = "tier-gcs"))]
#[tokio::test]
async fn gcs_stub_returns_internal_error() {
    let list = GcsVersionedList::new("my-bucket", "prefix/");
    let err = list
        .enumerate(None, None, &mut |_| Ok(()))
        .await
        .expect_err("stub must error");
    match err {
        CrabError::Internal(msg) => assert!(
            msg.contains("GCS"),
            "expected GCS hint in message, got {msg:?}"
        ),
        other => panic!("expected Internal, got {other:?}"),
    }
}

#[cfg(feature = "tier-azure")]
#[test]
fn azure_blob_record_maps_version_and_deleted_state() {
    let blob: azure_storage_blobs::prelude::Blob = quick_xml::de::from_str(
        r#"
<Blob>
  <Name>prefix/file.bin</Name>
  <VersionId>2023-11-14T22:13:20.0000000Z</VersionId>
  <IsCurrentVersion>false</IsCurrentVersion>
  <Deleted>true</Deleted>
  <Properties>
    <Creation-Time>Tue, 14 Nov 2023 22:13:20 GMT</Creation-Time>
    <Last-Modified>Tue, 14 Nov 2023 22:13:20 GMT</Last-Modified>
    <Etag>0x8DBE55</Etag>
    <Content-Length>42</Content-Length>
    <Content-Type>application/octet-stream</Content-Type>
    <Content-Encoding />
    <Content-Language />
    <Content-Disposition />
    <BlobType>BlockBlob</BlobType>
    <DeletedTime>Tue, 14 Nov 2023 22:15:00 GMT</DeletedTime>
    <ServerEncrypted>true</ServerEncrypted>
  </Properties>
</Blob>
"#,
    )
    .unwrap();

    let records = azure_records_from_blob("prefix", &blob).unwrap();

    assert_eq!(
        records,
        vec![
            VersionRecord {
                key: "file.bin".to_owned(),
                version_id: "2023-11-14T22:13:20.0000000Z".to_owned(),
                size: 42,
                etag: Some("0x8DBE55".to_owned()),
                last_modified: 1_700_000_000,
                is_delete_marker: false,
            },
            VersionRecord {
                key: "file.bin".to_owned(),
                version_id: "2023-11-14T22:13:20.0000000Z#delete".to_owned(),
                size: 0,
                etag: Some("0x8DBE55".to_owned()),
                last_modified: 1_700_000_100,
                is_delete_marker: true,
            },
        ]
    );
}

#[cfg(not(feature = "tier-azure"))]
#[tokio::test]
async fn azure_stub_returns_internal_error() {
    let list = AzureVersionedList::new("my-account", "my-container", "prefix/");
    let err = list
        .enumerate_at(0, &mut |_| Ok(()))
        .await
        .expect_err("stub must error");
    match err {
        CrabError::Internal(msg) => assert!(
            msg.contains("Azure"),
            "expected Azure hint in message, got {msg:?}"
        ),
        other => panic!("expected Internal, got {other:?}"),
    }
}

// --- VersionedListImpl dispatch ---

#[tokio::test]
async fn versioned_list_impl_dispatches_to_local() {
    // The enum wrapper should forward to the Local variant
    // without introducing its own sampling logic.
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "only.txt", b"hi");

    let wrapped: VersionedListImpl =
        VersionedListImpl::Local(LocalVersionedList::new(tmp.path().to_path_buf()));
    let sample = wrapped.sample(10).await.unwrap();
    assert_eq!(sample.records.len(), 1);
    assert_eq!(sample.records[0].key, "only.txt");
}

#[cfg(not(feature = "tier-s3"))]
#[tokio::test]
async fn versioned_list_impl_dispatches_to_s3_stub() {
    let wrapped: VersionedListImpl = VersionedListImpl::S3(S3VersionedList::new("b", ""));
    let err = wrapped.sample(10).await.expect_err("stub must error");
    assert!(matches!(err, CrabError::Internal(_)));
}
