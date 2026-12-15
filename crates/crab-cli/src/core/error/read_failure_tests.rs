use super::*;
use std::time::Duration;

#[test]
fn remote_git_corruption_keeps_integrity_diagnostics_and_typed_source() {
    use crab_remote_git::{CorruptionStage, Error as RemoteGitError};
    for source in [
        RemoteGitError::Corrupt {
            stage: CorruptionStage::PackEntry,
        },
        RemoteGitError::SharedRead {
            source: std::sync::Arc::new(RemoteGitError::Corrupt {
                stage: CorruptionStage::PackIndex,
            }),
        },
        RemoteGitError::Metadata(crab_metadata::error::MetadataError::CorruptObject {
            path: "remote Git metadata".to_owned(),
            reason: "invalid committed bytes".to_owned(),
        }),
    ] {
        let error = CrabError::from(ReadError::RemoteGit(source));
        let mut current: Option<&(dyn Error + 'static)> = Some(&error);
        let mut retained = false;
        while let Some(source) = current {
            retained |= source.downcast_ref::<RemoteGitError>().is_some();
            current = source.source();
        }
        assert_eq!(
            (
                error.code(),
                error.category(),
                error.exit_code(),
                error.is_retryable(),
                retained
            ),
            ("CRAB-E0020", ErrorCategory::Integrity, 4, false, true)
        );
    }
}

fn storage_errors() -> Vec<StorageError> {
    use crab_storage::identity::StorageProviderKind;

    let transport = || object_store::Error::Generic {
        store: "test-origin",
        source: Box::new(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
    };
    let path = || "repo/xorbs/object".to_owned();
    vec![
        StorageError::NetworkTransient {
            source: transport(),
        },
        StorageError::Throttled {
            retry_after: Some(Duration::from_millis(275)),
            source: Some(transport()),
        },
        StorageError::Throttled {
            retry_after: None,
            source: None,
        },
        StorageError::StateConflict { path: path() },
        StorageError::NotFound { path: path() },
        StorageError::InvalidHash {
            hash: "invalid".into(),
        },
        StorageError::CorruptObject {
            path: path(),
            reason: "invalid footer".into(),
        },
        StorageError::NotSupported {
            source: object_store::Error::NotSupported {
                source: "unsupported operation".into(),
            },
        },
        StorageError::UnsupportedProvider {
            provider: StorageProviderKind::Local,
        },
        StorageError::InvalidStaticEnvTarget {
            target: "invalid".into(),
            reason: "missing bucket".into(),
        },
        StorageError::StaticEnvProviderMismatch {
            expected: StorageProviderKind::S3,
            actual: StorageProviderKind::Gcs,
            bucket: "test-bucket".into(),
        },
        StorageError::ProviderConfig {
            provider: StorageProviderKind::S3,
            bucket: "test-bucket".into(),
            source: transport(),
        },
        StorageError::InvalidObjectStoreUrl {
            url: "invalid".into(),
            source: url::ParseError::RelativeUrlWithoutBase,
        },
        StorageError::UrlStoreConfig {
            url: "s3://test-bucket".into(),
            source: transport(),
        },
        StorageError::AuthFailed { path: path() },
        StorageError::AuthExpired { path: path() },
        StorageError::NoCredentials,
        StorageError::Forbidden { path: path() },
        StorageError::Io {
            source: std::io::Error::from(std::io::ErrorKind::Interrupted),
        },
        StorageError::Io {
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        },
        StorageError::Cancelled,
        StorageError::ReadRejected {
            source: "caller budget exhausted".into(),
        },
        StorageError::MultipartJournal {
            operation: "claim",
            source: Box::new(std::io::Error::from(std::io::ErrorKind::Interrupted)),
        },
        StorageError::MultipartJournal {
            operation: "record_part",
            source: Box::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        },
        StorageError::MultipartJournal {
            operation: "renew",
            source: "journal lease lost".into(),
        },
        StorageError::ObjectStore {
            source: transport(),
        },
        StorageError::ObjectStore {
            source: object_store::Error::Precondition {
                path: path(),
                source: "generation changed".into(),
            },
        },
        StorageError::ObjectStore {
            source: object_store::Error::PermissionDenied {
                path: path(),
                source: "denied".into(),
            },
        },
        StorageError::Internal("invariant failed".into()),
    ]
}

#[test]
fn throttling_source_survives_direct_and_read_diagnostics() {
    let storage = || {
        crab_storage::map_object_store_error(
            object_store::Error::Generic {
                store: "test provider",
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "service unavailable",
                )),
            },
            "repo/object",
        )
    };
    for error in [
        CrabError::from(storage()),
        CrabError::Read(ReadFailure(ReadError::Storage(storage()))),
    ] {
        assert_eq!(error.code(), "CRAB-E0002");
        assert_eq!(
            error.details_json(),
            serde_json::json!({"retry_after_ms": null})
        );
        assert_eq!(
            retry_class(&error),
            RetryClass::Throttled { retry_after: None }
        );
        let cause = std::iter::successors(error.source(), |source| (*source).source())
            .find_map(|source| source.downcast_ref::<std::io::Error>())
            .unwrap();
        assert_eq!(cause.kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[test]
fn nested_storage_diagnostics_match_direct_product_conversion() {
    fn retained_storage(error: &CrabError) -> Option<&StorageError> {
        std::iter::successors(error.source(), |source| (*source).source()).find_map(|source| {
            source.downcast_ref::<StorageError>().or_else(|| {
                match source.downcast_ref::<crab_remote_git::Error>() {
                    Some(crab_remote_git::Error::Storage(storage)) => Some(storage),
                    _ => None,
                }
            })
        })
    }
    let wrappers: [fn(StorageError) -> CrabError; 2] = [
        |source| {
            CrabError::Read(ReadFailure(ReadError::CacheStore(
                crab_cache_store::CacheStoreError::Storage(source),
            )))
        },
        |source| CrabError::from(crab_remote_git::Error::Storage(source)),
    ];
    for wrap in wrappers {
        for (source, direct) in storage_errors().into_iter().zip(storage_errors()) {
            let direct = CrabError::from(direct);
            let nested = wrap(source);
            let source_before = retained_storage(&nested).map(std::ptr::from_ref);

            assert_eq!(nested.code(), direct.code(), "{direct:?}");
            assert_eq!(nested.exit_code(), direct.exit_code(), "{direct:?}");
            assert_eq!(nested.category(), direct.category(), "{direct:?}");
            assert_eq!(nested.is_retryable(), direct.is_retryable(), "{direct:?}");
            assert_eq!(nested.hint(), direct.hint(), "{direct:?}");
            assert_eq!(nested.docs_anchor(), direct.docs_anchor(), "{direct:?}");
            assert_eq!(nested.details_json(), direct.details_json(), "{direct:?}");
            assert_eq!(nested.to_string(), direct.to_string(), "{direct:?}");
            let retry = match retry_class(&direct) {
                RetryClass::InspectErrno => RetryClass::Fatal,
                class => class,
            };
            assert_eq!(retry_class(&nested), retry, "{direct:?}");
            let source_after = retained_storage(&nested).map(std::ptr::from_ref);
            assert_eq!(
                (source_before.is_some(), source_before),
                (true, source_after)
            );
        }
    }
}

#[tokio::test]
async fn real_reconstruction_keeps_transport_classification_above_inner_io() {
    use futures_util::TryStreamExt;
    use object_store::ObjectStore;

    let directory = tempfile::tempdir().unwrap();
    let content = bytes::Bytes::from_static(b"verified original payload");
    let (runtime, pointer, counted) =
        crate::read::test_support::stored_file(directory.path(), content, false)
            .await
            .unwrap();
    let objects: Vec<_> = counted.list(None).try_collect().await.unwrap();
    let xorb = objects
        .iter()
        .find(|object| {
            matches!(
                crab_cache::cache_key_for_path(object.location.as_ref()),
                Some(crab_cache::CacheKey::Xorb(_))
            )
        })
        .unwrap();
    counted.block_body_reads_for(&xorb.location);
    let error = runtime
        .reconstruct_from_pointer(&pointer.serialize())
        .await
        .unwrap_err();

    assert_eq!(error.code(), "CRAB-E0001", "{error:?}");
    assert_eq!(error.exit_code(), 1);
    assert_eq!(error.category(), ErrorCategory::Transient);
    assert_eq!(retry_class(&error), RetryClass::Transient);
    assert!(
        std::iter::successors(error.source(), |source| (*source).source())
            .any(|source| source.is::<crab_read::ReconstructionError>())
    );
    assert!(
        std::iter::successors(error.source(), |source| (*source).source()).any(|source| matches!(
            source.downcast_ref::<StorageError>(),
            Some(StorageError::NetworkTransient { .. })
        ))
    );
    assert!(
        std::iter::successors(error.source(), |source| (*source).source())
            .any(|source| source.is::<std::io::Error>())
    );
}
