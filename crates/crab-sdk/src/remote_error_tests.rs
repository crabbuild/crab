use super::*;

#[tokio::test]
async fn capsule_decoder_errors_keep_io_kind_and_source_through_both_read_apis() {
    use std::error::Error as _;

    for captured_read in [false, true] {
        let gate = tokio::sync::Semaphore::new(0);
        gate.close();
        let admission = crab_metadata::error::MetadataError::CapsuleDecodeAdmission {
            source: gate.acquire().await.unwrap_err(),
        };
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let worker = crab_metadata::error::MetadataError::CapsuleDecodeWorker {
            source: task.await.unwrap_err(),
        };
        for source in [admission, worker] {
            let is_worker = matches!(
                &source,
                crab_metadata::error::MetadataError::CapsuleDecodeWorker { .. }
            );
            let error = if captured_read {
                read_error(crab_read::ReadError::Metadata(source))
            } else {
                remote_error(crab_remote_git::Error::Metadata(source))
            };
            assert_eq!(error.kind(), ErrorKind::Io);
            assert!(
                std::iter::successors(error.source(), |source| (*source).source()).any(|source| {
                    if is_worker {
                        source
                            .downcast_ref::<tokio::task::JoinError>()
                            .is_some_and(tokio::task::JoinError::is_cancelled)
                    } else {
                        source.is::<tokio::sync::AcquireError>()
                    }
                })
            );
        }
    }
}

#[test]
fn checkpoint_cache_json_error_keeps_corruption_and_source_through_both_read_apis() {
    use std::error::Error as _;
    for captured_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RefHeadCacheRecord {
            source: serde_json::from_slice::<serde_json::Value>(b"{").unwrap_err(),
        };
        let error = if captured_read {
            read_error(crab_read::ReadError::Metadata(source))
        } else {
            remote_error(crab_remote_git::Error::Metadata(source))
        };
        assert_eq!(error.kind(), ErrorKind::Corruption);
        assert!(
            std::iter::successors(error.source(), |source| (*source).source())
                .any(|source| source.is::<serde_json::Error>())
        );
    }
}

#[test]
fn checkpoint_cache_codec_error_keeps_corruption_and_source_through_both_read_apis() {
    use std::error::Error as _;

    for captured_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RefHeadCacheCodec {
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "cache gzip fixture"),
        };
        let error = if captured_read {
            read_error(crab_read::ReadError::Metadata(source))
        } else {
            remote_error(crab_remote_git::Error::Metadata(source))
        };
        assert_eq!(error.kind(), ErrorKind::Corruption);
        assert!(
            std::iter::successors(error.source(), |source| (*source).source()).any(|source| {
                source
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|source| {
                        source.kind() == std::io::ErrorKind::InvalidData
                            && source.to_string() == "cache gzip fixture"
                    })
            })
        );
    }
}

#[test]
fn admission_failure_keeps_its_kind_through_cache_and_io_wrappers() {
    let sources: [(Box<dyn std::error::Error + Send + Sync>, ErrorKind); 3] = [
        (
            Box::new(crab_remote_git::Error::Cancelled),
            ErrorKind::Cancelled,
        ),
        (
            Box::new(crab_remote_git::Error::LimitExceeded {
                limit: "fetched bytes",
                actual: 2,
                maximum: 1,
            }),
            ErrorKind::LimitExceeded,
        ),
        (
            Box::new(crab_storage::StorageError::Cancelled),
            ErrorKind::Cancelled,
        ),
    ];
    for (source, expected) in sources {
        let source = crab_storage::StorageError::ReadRejected { source };
        let wrapped = object_store::Error::Generic {
            store: "cache",
            source: Box::new(std::io::Error::other(source)),
        };
        assert_eq!(object_store_kind(&wrapped), expected);
        let mapped = crab_storage::map_object_store_error(wrapped, "object");
        assert_eq!(storage_kind(&mapped), expected);
    }
}

#[test]
fn visibility_proof_limit_is_a_limit_not_corruption() {
    let error = crab_metadata::error::MetadataError::VisibilityProofLimit {
        proof: "shared Git visibility",
        unit: "byte",
        maximum: 512,
    };
    assert_eq!(metadata_kind(&error), ErrorKind::LimitExceeded);
}

#[test]
fn framing_corruption_keeps_its_kind_through_metadata_and_io_wrappers() {
    let terminal = object_store::Error::NotSupported {
        source: Box::new(crab_storage::StorageError::CorruptObject {
            path: "object".into(),
            reason: "invalid response length".into(),
        }),
    };
    assert_eq!(object_store_kind(&terminal), ErrorKind::Corruption);
    let metadata = crab_metadata::error::MetadataError::Io {
        source: std::io::Error::other(terminal),
    };
    assert_eq!(metadata_kind(&metadata), ErrorKind::Corruption);
}

#[test]
fn operation_and_close_failures_remain_separately_observable() {
    let error = remote_error(crab_remote_git::Error::CloseAfterFailure {
        operation: Box::new(crab_remote_git::Error::Cancelled),
        close: crab_metadata::error::MetadataError::Io {
            source: std::io::Error::other("injected close failure"),
        },
    });
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    let cleanup = error.cleanup_error().unwrap();
    assert_eq!(cleanup.kind(), ErrorKind::Io);
    assert!(std::error::Error::source(cleanup).is_some());
    assert!(std::error::Error::source(&error).is_some());
    assert!(!format!("{error:?}").contains("injected"));
}

#[test]
fn consumer_failure_keeps_its_category_and_secondary_close_source() {
    let primary = Error::with_source(
        ErrorKind::InvalidInput,
        "invalid range",
        std::io::Error::other("caller diagnostic"),
    );
    let error = remote_error(crab_remote_git::Error::CloseAfterFailure {
        operation: Box::new(consumer_error(primary)),
        close: crab_metadata::error::MetadataError::Io {
            source: std::io::Error::other("close diagnostic"),
        },
    });
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .is_some()
    );
    assert_eq!(error.cleanup_error().unwrap().kind(), ErrorKind::Io);
}
