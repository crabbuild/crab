use super::*;

#[test]
fn format_upgrade_error_survives_direct_and_read_boundaries() {
    for through_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
            found: 1,
            supported: 2,
        };
        let message = source.to_string();
        let error = if through_read {
            AuthServerError::from(crab_read::ReadError::Metadata(source))
        } else {
            AuthServerError::from(source)
        };
        assert!(matches!(&error, AuthServerError::Io(error)
            if matches!(error.get_ref().and_then(|source| source.downcast_ref::<crab_metadata::error::MetadataError>()),
                Some(crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired { found: 1, supported: 2 }))));
        let output = crate::output::render_json_result::<()>(
            crate::output::HelperOutputPolicy::Receive,
            Err(error),
        );
        assert_eq!(output.exit_code, 1);
        assert!(
            output
                .stderr
                .as_deref()
                .is_some_and(|text| text.contains(&message))
        );
    }
}

#[tokio::test]
async fn capsule_decoder_errors_retain_sources_at_receive_boundaries() {
    use std::error::Error;

    for through_read in [false, true] {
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
            let error = if through_read {
                AuthServerError::from(crab_read::ReadError::Metadata(source))
            } else {
                AuthServerError::from(source)
            };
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
fn checkpoint_cache_json_source_survives_direct_and_read_boundaries() {
    use std::error::Error;
    for through_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RefHeadCacheRecord {
            source: serde_json::from_slice::<serde_json::Value>(b"{").unwrap_err(),
        };
        let error = if through_read {
            AuthServerError::from(crab_read::ReadError::Metadata(source))
        } else {
            AuthServerError::from(source)
        };
        assert!(
            std::iter::successors(error.source(), |source| (*source).source())
                .any(|source| source.is::<serde_json::Error>())
        );
    }
}

#[test]
fn checkpoint_cache_codec_source_survives_direct_and_read_boundaries() {
    use std::error::Error;

    for through_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RefHeadCacheCodec {
            source: io::Error::new(io::ErrorKind::InvalidData, "cache gzip fixture"),
        };
        let error = if through_read {
            AuthServerError::from(crab_read::ReadError::Metadata(source))
        } else {
            AuthServerError::from(source)
        };
        assert!(
            std::iter::successors(error.source(), |source| (*source).source()).any(|source| {
                source.downcast_ref::<io::Error>().is_some_and(|source| {
                    source.kind() == io::ErrorKind::InvalidData
                        && source.to_string() == "cache gzip fixture"
                })
            })
        );
    }
}

#[test]
fn shared_availability_failure_retains_nested_source() {
    use std::error::Error;

    let source = io::Error::new(io::ErrorKind::PermissionDenied, "restore denied");
    let error = AuthServerError::from(crab_read::ReadError::availability(source));
    let nested = std::iter::successors(error.source(), |source| (*source).source())
        .find_map(|source| source.downcast_ref::<io::Error>())
        .unwrap();
    assert_eq!(nested.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn shared_origin_integrity_retains_the_source_error() {
    use std::error::Error as _;

    let error = AuthServerError::from(crab_read::ReadError::from(
        crab_cache_store::CacheStoreError::OriginIntegrity {
            path: "xorbs/bad".into(),
            source: crab_cache::CacheError::CorruptObject {
                path: "xorb".into(),
                reason: "invalid footer".into(),
            },
        },
    ));
    assert!(matches!(&error, AuthServerError::OriginIntegrity { path, .. } if path == "xorbs/bad"));
    assert!(error.source().unwrap().is::<crab_cache::CacheError>());
}

#[test]
fn uncertain_journal_commit_survives_direct_and_read_boundaries() {
    for through_read in [false, true] {
        let source = crab_metadata::error::MetadataError::RefJournalCommitUncertain {
            transaction_id: "a".repeat(64),
            source: Box::new(crab_storage::StorageError::Io {
                source: io::Error::new(io::ErrorKind::ConnectionReset, "write reply lost"),
            }),
            verification: None,
        };
        let mapped = if through_read {
            AuthServerError::from(crab_read::ReadError::Metadata(source))
        } else {
            AuthServerError::from(source)
        };
        let AuthServerError::Io(error) = mapped else {
            panic!("expected typed I/O error");
        };
        assert!(
            matches!(error.get_ref().and_then(|source| source.downcast_ref::<crab_metadata::error::MetadataError>()),
            Some(crab_metadata::error::MetadataError::RefJournalCommitUncertain { transaction_id, .. }) if transaction_id == &"a".repeat(64))
        );
    }
}

#[test]
fn metadata_size_limits_survive_direct_and_read_boundaries() {
    for through_read in [false, true] {
        for source in [
            crab_metadata::error::MetadataError::CheckpointSize {
                bytes: 1024,
                maximum: 512,
            },
            crab_metadata::error::MetadataError::CheckpointFooterSize {
                bytes: 1024,
                maximum: 512,
            },
            crab_metadata::error::MetadataError::VisibilityProofLimit {
                proof: "shared Git visibility",
                unit: "byte",
                maximum: 512,
            },
        ] {
            let expected = (std::mem::discriminant(&source), source.to_string());
            let error = if through_read {
                AuthServerError::from(crab_read::ReadError::Metadata(source))
            } else {
                AuthServerError::from(source)
            };
            let AuthServerError::Io(error) = error else {
                panic!("expected a typed metadata size limit");
            };
            let source = error
                .get_ref()
                .and_then(|source| source.downcast_ref::<crab_metadata::error::MetadataError>());
            assert_eq!(
                source.map(|source| (std::mem::discriminant(source), source.to_string())),
                Some(expected)
            );
        }
    }
}

#[tokio::test]
async fn metadata_lookup_errors_survive_direct_and_read_wrapping() {
    for through_read in [false, true] {
        let gate = tokio::sync::Semaphore::new(0);
        gate.close();
        let source = crab_metadata::error::MetadataError::FileLookupAdmission {
            source: gate.acquire().await.unwrap_err(),
        };
        let error = if through_read {
            AuthServerError::from(crab_read::ReadError::Metadata(source))
        } else {
            AuthServerError::from(source)
        };
        let AuthServerError::Io(error) = error else {
            panic!("expected read I/O failure");
        };
        assert!(
            error
                .get_ref()
                .and_then(|source| source.downcast_ref::<crab_metadata::error::MetadataError>())
                .is_some()
        );
    }
}
