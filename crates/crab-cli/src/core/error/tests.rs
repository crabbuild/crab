use super::*;

#[test]
fn checkpoint_uncertain_publication_keeps_evidence_without_blind_retry() {
    let error = CrabError::from(crab_remote::checkpoint::CheckpointError::Write(
        crab_write::WriteError::CapsuleCheckpointCommitUncertain {
            checkpoint_hash: "a".repeat(64),
            source: Box::new(crab_storage::StorageError::NetworkTransient {
                source: object_store::Error::Generic {
                    store: "fixture",
                    source: std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "uncertain checkpoint update",
                    )
                    .into(),
                },
            }),
            verification: Some(Box::new(crab_write::WriteError::Cancelled)),
        },
    ));
    assert!(!error.is_retryable());
    let CrabError::Io(io) = &error else {
        panic!("uncertain publication lost its typed cause: {error:?}");
    };
    let source = io
        .get_ref()
        .unwrap()
        .downcast_ref::<crab_write::WriteError>()
        .unwrap();
    assert!(
        matches!(source, crab_write::WriteError::CapsuleCheckpointCommitUncertain { checkpoint_hash, verification, .. } if checkpoint_hash == &"a".repeat(64) && matches!(verification.as_deref(), Some(crab_write::WriteError::Cancelled)))
    );
}

#[tokio::test]
async fn checkpoint_worker_failure_retains_join_cause() {
    let worker = tokio::spawn(std::future::pending::<()>());
    worker.abort();
    let error = CrabError::from(crab_remote::checkpoint::CheckpointError::Worker(
        worker.await.unwrap_err(),
    ));
    let CrabError::Io(io) = error else {
        panic!("worker failure lost its typed cause: {error:?}");
    };
    assert!(
        io.get_ref()
            .unwrap()
            .downcast_ref::<tokio::task::JoinError>()
            .unwrap()
            .is_cancelled()
    );
}

#[test]
fn checkpoint_provider_error_keeps_retry_classification_and_cause() {
    let error = CrabError::from(crab_remote::checkpoint::CheckpointError::Storage(
        crab_storage::StorageError::NetworkTransient {
            source: object_store::Error::Generic {
                store: "fixture",
                source: std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "provider connection reset",
                )
                .into(),
            },
        },
    ));
    assert!(
        matches!(&error, CrabError::NetworkTransient(_)),
        "{error:?}"
    );
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .to_string()
            .contains("provider connection reset")
    );
}

#[test]
fn hydration_failure_preserves_cause_diagnostics() {
    use std::error::Error;

    for source in [
        CrabError::Forbidden {
            path: "xorbs/private".into(),
        },
        CrabError::Throttled {
            retry_after: Some(Duration::from_secs(3)),
            source: None,
        },
        CrabError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
    ] {
        let source = std::sync::Arc::new(source);
        let failure = CrabError::HydrationFailed {
            failed: 2,
            source: source.clone(),
        };
        assert_eq!(failure.code(), source.code());
        assert_eq!(
            crate::core::error_catalog::error_code(&failure),
            source.code()
        );
        assert_eq!(failure.exit_code(), source.exit_code());
        assert_eq!(failure.category(), source.category());
        assert_eq!(failure.is_retryable(), source.is_retryable());
        assert_eq!(failure.hint(), source.hint());
        assert_eq!(failure.docs_anchor(), source.docs_anchor());
        assert_eq!(
            failure.details_json(),
            serde_json::json!({
                "failed_files": 2, "cause": source.details_json(),
            })
        );
        let cause = failure
            .source()
            .unwrap()
            .downcast_ref::<std::sync::Arc<CrabError>>()
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(cause, &source));
    }
}

#[test]
fn incomplete_catalog_capture_survives_cli_conversion() {
    use std::error::Error;
    let error = CrabError::from(crab_read::ReadError::IncompleteCatalogView);
    assert!(
        std::iter::successors(error.source(), |source| (*source).source()).any(|source| matches!(
            source.downcast_ref::<crab_read::ReadError>(),
            Some(crab_read::ReadError::IncompleteCatalogView)
        ))
    );
}

#[tokio::test]
async fn term_resolution_task_source_survives_cli_conversion() {
    use std::error::Error;

    let worker = tokio::spawn(async { panic!("resolution worker fixture") });
    let error = CrabError::from(crab_read::ReadError::ResolutionTask(
        worker.await.unwrap_err(),
    ));
    let source = std::iter::successors(error.source(), |source| (*source).source())
        .find_map(|source| source.downcast_ref::<tokio::task::JoinError>())
        .expect("CLI conversion must preserve the task failure");
    assert!(source.is_panic());
    let previous = CrabError::Internal("resolution worker fixture".into());
    assert_eq!(error.code(), previous.code());
    assert_eq!(error.exit_code(), previous.exit_code());
    assert_eq!(error.category(), previous.category());
    assert_eq!(error.is_retryable(), previous.is_retryable());
}

#[tokio::test]
async fn replica_readiness_task_source_survives_cli_conversion() {
    use std::error::Error;

    let worker = tokio::spawn(async { panic!("readiness worker fixture") });
    let error = CrabError::from(crab_read::ReadError::ReadinessTask(
        worker.await.unwrap_err(),
    ));
    let source = std::iter::successors(error.source(), |source| (*source).source())
        .find_map(|source| source.downcast_ref::<tokio::task::JoinError>())
        .expect("CLI conversion must preserve the task failure");

    assert!(source.is_panic());
}

#[test]
fn malformed_lock_preserves_object_path_and_json_source() {
    use std::error::Error;

    let path = "repo/lfs/locks/object";
    let error = CrabError::from(crab_lfs::LfsLockError::Corrupt {
        path: path.into(),
        source: serde_json::from_slice::<crab_lfs::LockRecord>(b"{").unwrap_err(),
    });
    assert_eq!(error.category(), ErrorCategory::Integrity);
    assert_eq!(error.code(), "CRAB-E0020");
    assert_eq!(error.details_json()["path"], path);
    assert!(
        std::iter::successors(error.source(), |source| (*source).source())
            .any(|source| source.downcast_ref::<serde_json::Error>().is_some())
    );
}

#[test]
fn metadata_json_sources_survive_cli_conversion() {
    use std::error::Error;

    let source = || serde_json::from_slice::<serde_json::Value>(b"{").unwrap_err();
    for error in [
        CrabError::from(crab_metadata::error::MetadataError::GitObjectIndexRecord {
            source: source(),
        }),
        CrabError::from(crab_metadata::error::MetadataError::RefHeadCacheRecord {
            source: source(),
        }),
        CrabError::from(crab_remote::checkpoint::CheckpointError::SourceInventoryRecord(source())),
    ] {
        assert!(
            std::iter::successors(error.source(), |source| (*source).source())
                .any(|source| source.downcast_ref::<serde_json::Error>().is_some())
        );
    }
}

#[test]
fn checkpoint_cache_codec_source_survives_cli_conversion() {
    use std::error::Error;

    let error = CrabError::from(crab_metadata::error::MetadataError::RefHeadCacheCodec {
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "cache gzip fixture"),
    });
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

#[tokio::test]
async fn checkpoint_cache_task_source_survives_cli_conversion() {
    use std::error::Error;

    let worker = tokio::task::spawn_blocking(|| panic!("cache encoder fixture"));
    let error = CrabError::from(crab_read::ReadError::RefHeadCacheTask(
        worker.await.unwrap_err(),
    ));
    assert!(
        std::iter::successors(error.source(), |source| (*source).source()).any(|source| {
            source
                .downcast_ref::<tokio::task::JoinError>()
                .is_some_and(tokio::task::JoinError::is_panic)
        })
    );
}

#[test]
fn availability_preserves_product_diagnostics() {
    use std::error::Error;

    for source in [
        CrabError::NoCredentials,
        CrabError::AuthExpired {
            path: "xorbs/archive".into(),
        },
        CrabError::Throttled {
            retry_after: Some(Duration::from_secs(3)),
            source: None,
        },
        CrabError::Cancelled,
    ] {
        let code = source.code();
        let category = source.category();
        let exit_code = source.exit_code();
        let retry = crate::storage::retry::retry_class(&source);
        let details = source.details_json();
        let message = source.to_string();
        let error = CrabError::from(crab_read::ReadError::availability(source));
        assert_eq!(error.code(), code);
        assert_eq!(crate::core::error_catalog::error_code(&error), code);
        assert_eq!(error.category(), category);
        assert_eq!(error.exit_code(), exit_code);
        assert_eq!(crate::storage::retry::retry_class(&error), retry);
        assert_eq!(error.details_json(), details);
        assert_eq!(error.to_string(), message);
        assert!(
            std::iter::successors(error.source(), |source| (*source).source())
                .any(|source| source.is::<CrabError>())
        );
    }
}

#[test]
fn uncertain_journal_commit_survives_write_and_read_boundaries() {
    for through_write in [false, true] {
        let source = crab_metadata::error::MetadataError::RefJournalCommitUncertain {
            transaction_id: "a".repeat(64),
            source: Box::new(crab_storage::StorageError::Io {
                source: std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "write reply lost",
                ),
            }),
            verification: None,
        };
        let mapped = if through_write {
            CrabError::from(crab_write::WriteError::Metadata(source))
        } else {
            CrabError::from(crab_read::ReadError::Metadata(source))
        };
        let CrabError::Io(error) = mapped else {
            panic!("expected typed I/O error");
        };
        assert!(
            matches!(error.get_ref().and_then(|source| source.downcast_ref::<crab_metadata::error::MetadataError>()),
            Some(crab_metadata::error::MetadataError::RefJournalCommitUncertain { transaction_id, .. }) if transaction_id == &"a".repeat(64))
        );
    }
}

#[test]
fn metadata_lookup_limit_is_a_protocol_rejection() {
    let error = CrabError::from(crab_metadata::error::MetadataError::FileLookupLimit {
        resource: "shard visits",
        maximum: 4,
    });
    assert_eq!(error.code(), "CRAB-E0060");
}

#[test]
fn capsule_protocol_read_limit_is_a_protocol_rejection() {
    let error = CrabError::from(crab_read::ReadError::CapsuleReadLimit {
        resource: "frontier bytes",
        maximum: 1024,
    });
    assert_eq!(error.code(), "CRAB-E0060");
}

#[test]
fn dependency_verifier_errors_keep_cli_semantics() {
    let cancelled = CrabError::from(crab_read::ReadError::GitWalk(
        crab_git::walk::WalkError::Cancelled,
    ));
    assert!(matches!(cancelled, CrabError::Cancelled));

    let missing = CrabError::from(crab_read::ReadError::Lfs(
        crab_lfs::LfsError::ObjectMissing {
            oid: "a".repeat(64),
        },
    ));
    assert!(matches!(
        missing,
        CrabError::LfsObjectMissing { oid } if oid == "a".repeat(64)
    ));
}

#[test]
fn capsule_root_change_is_a_cas_conflict() {
    let error = CrabError::from(crab_write::WriteError::CapsuleRootChanged {
        path: "repositories/test/root".to_owned(),
    });
    assert!(
        matches!(error, CrabError::CasConflict { path, .. } if path == "repositories/test/root")
    );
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
                CrabError::from(crab_read::ReadError::Metadata(source))
            } else {
                CrabError::from(source)
            };
            let CrabError::Io(error) = error else {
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

#[test]
fn capsule_protocol_contract_error_retains_its_source() {
    let error = CrabError::from(crab_metadata::error::MetadataError::CapsuleContract {
        record: "root",
        reason: "invalid digest".to_owned(),
    });
    let CrabError::Io(error) = error else {
        panic!("expected typed I/O error");
    };
    assert!(
        error
            .get_ref()
            .and_then(|source| { source.downcast_ref::<crab_metadata::error::MetadataError>() })
            .is_some()
    );
}

#[tokio::test]
async fn metadata_worker_errors_retain_their_sources() {
    for through_read in [false, true] {
        let gate = tokio::sync::Semaphore::new(0);
        gate.close();
        let admission = crab_metadata::error::MetadataError::FileLookupAdmission {
            source: gate.acquire().await.unwrap_err(),
        };
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let worker = crab_metadata::error::MetadataError::FileLookupWorker {
            source: task.await.unwrap_err(),
        };
        let decode_admission = crab_metadata::error::MetadataError::CapsuleDecodeAdmission {
            source: gate.acquire().await.unwrap_err(),
        };
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let decode_worker = crab_metadata::error::MetadataError::CapsuleDecodeWorker {
            source: task.await.unwrap_err(),
        };
        for source in [admission, worker, decode_admission, decode_worker] {
            let error = if through_read {
                CrabError::from(crab_read::ReadError::Metadata(source))
            } else {
                CrabError::from(source)
            };
            let CrabError::Io(error) = error else {
                panic!("expected read I/O failure");
            };
            assert!(error.get_ref().is_some_and(|error| {
                error
                    .downcast_ref::<crab_metadata::error::MetadataError>()
                    .is_some()
            }));
        }
    }
}

#[test]
fn origin_integrity_keeps_typed_source_and_terminal_classification() {
    use std::error::Error as _;

    let error = CrabError::from(crab_read::ReadError::from(
        crab_cache_store::CacheStoreError::OriginIntegrity {
            path: "xorbs/bad".into(),
            source: crab_cache::CacheError::HashMismatch {
                requested: "expected".into(),
                actual: "corrupt".into(),
            },
        },
    ));
    assert!(error.source().unwrap().is::<crab_cache::CacheError>());
    assert_eq!(error.code(), "CRAB-E0020");
    assert_eq!(error.code(), crate::core::error_catalog::error_code(&error));
    assert_eq!(error.exit_code(), 4);
    assert_eq!(error.category(), ErrorCategory::Integrity);
    assert!(!error.is_retryable());
    assert_eq!(error.details_json()["origin"], "object-store");
    assert_eq!(
        crate::storage::retry::retry_class(&error),
        crate::storage::retry::RetryClass::Fatal
    );
}

#[test]
fn uninitialized_repository_has_actionable_terminal_and_machine_output() {
    let error = CrabError::RepositoryNotInitialized {
        url: "crab://team-data/models".to_owned(),
    };

    assert_eq!(error.code(), "CRAB-E0032");
    assert_eq!(error.exit_code(), 1);
    assert_eq!(error.category(), ErrorCategory::Permanent);
    assert!(!error.is_retryable());
    assert_eq!(
        error.details_json(),
        serde_json::json!({
            "remote_url": "crab://team-data/models",
            "command": "crab init crab://team-data/models",
        })
    );
    let rendered = crate::core::error_catalog::render(&error).text;
    assert!(rendered.contains("remote repository is not initialized"));
    assert!(rendered.contains("crab init crab://team-data/models"));
    assert!(rendered.contains("cli/getting-started/first-repository"));
}

#[test]
fn unsafe_cache_path_keeps_the_original_source() {
    let error = CrabError::from(crab_cache::CacheError::UnsafeRoot {
        path: "cache/chunks".into(),
        reason: "unsafe permissions".into(),
    });
    let CrabError::Io(source) = error else {
        panic!("unsafe cache access must be a permission error");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(source.get_ref().unwrap().is::<crab_cache::CacheError>());
}

#[test]
fn cache_budget_conflict_is_a_configuration_error() {
    let error = CrabError::from(crab_cache::CacheError::BudgetConflict {
        path: "cache/chunks".into(),
        active_bytes: Some(1024),
        requested_bytes: Some(512),
    });
    let CrabError::Configuration { key, origin } = error else {
        panic!("cache budget conflicts must retain configuration attribution");
    };
    assert_eq!(key, "cache.max_bytes");
    assert!(origin.contains("active budget is 1024 bytes, requested 512 bytes"));
}

#[test]
fn cache_inspection_timeout_preserves_io_kind() {
    let error = CrabError::from(crab_cache::CacheError::InspectionTimeout {
        path: "cache/hints/shard-hints.sqlite".into(),
        timeout_ms: 5_000,
        source: rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
            None,
        ),
    });
    let CrabError::Io(source) = error else {
        panic!("cache inspection timeouts must retain I/O attribution");
    };

    assert_eq!(source.kind(), std::io::ErrorKind::TimedOut);
    let cache_error = source
        .get_ref()
        .unwrap()
        .downcast_ref::<crab_cache::CacheError>()
        .unwrap();
    assert!(
        std::error::Error::source(cache_error)
            .unwrap()
            .is::<rusqlite::Error>()
    );
}

#[test]
fn exit_code_non_fast_forward() {
    let err = CrabError::NonFastForward {
        ref_name: "refs/heads/main".into(),
        have: "aaa".into(),
        want: "bbb".into(),
    };
    assert_eq!(err.exit_code(), 2);
}

#[test]
fn exit_code_cas_and_ref_exists() {
    let cas = CrabError::CasConflict {
        path: "p".into(),
        expected_etag: None,
    };
    let rae = CrabError::RefAlreadyExists { name: "r".into() };
    let integration = CrabError::PushIntegrationFailed {
        command: "git pull --rebase --autostash origin main".into(),
        message: "CONFLICT".into(),
    };
    assert_eq!(cas.exit_code(), 3);
    assert_eq!(rae.exit_code(), 3);
    assert_eq!(integration.exit_code(), 3);
}

#[test]
fn exit_code_corrupt_variants() {
    let cases: Vec<CrabError> = vec![
        CrabError::CorruptObject {
            path: "p".into(),
            reason: "r".into(),
        },
        CrabError::ChunkNotFound { hash: "h".into() },
        CrabError::OriginIntegrity {
            path: "p".into(),
            source: crab_cache::CacheError::CorruptObject {
                path: "p".into(),
                reason: "r".into(),
            },
        },
        CrabError::HashMismatch {
            requested: "a".into(),
            actual: "b".into(),
        },
        CrabError::CrcMismatch {
            segment_id: 0,
            offset: 0,
        },
        CrabError::PackIntegrity {
            expected: "a".into(),
            computed: "b".into(),
        },
        CrabError::StagingCorrupt("bad".into()),
    ];
    for err in &cases {
        assert_eq!(err.exit_code(), 4, "expected 4 for {err}");
    }
}

#[test]
fn exit_code_io_and_storage() {
    let io = CrabError::Io(std::io::Error::new(std::io::ErrorKind::Other, "x"));
    assert_eq!(io.exit_code(), 5);
}

#[test]
fn exit_code_config() {
    let err = CrabError::Configuration {
        key: "k".into(),
        origin: "o".into(),
    };
    assert_eq!(err.exit_code(), 6);
}

#[test]
fn exit_code_credentials() {
    assert_eq!(CrabError::NoCredentials.exit_code(), 7);
    assert_eq!(CrabError::AuthFailed { path: "p".into() }.exit_code(), 7);
    assert_eq!(CrabError::AuthExpired { path: "p".into() }.exit_code(), 7);
    assert_eq!(CrabError::Forbidden { path: "p".into() }.exit_code(), 7);
}

#[test]
fn exit_code_incompatible() {
    let err = CrabError::IncompatibleFormat {
        required: "2.0".into(),
        found: "1.0".into(),
    };
    assert_eq!(err.exit_code(), 8);
}

#[test]
fn exit_code_internal() {
    assert_eq!(CrabError::Internal("bug".into()).exit_code(), 9);
}

#[test]
fn exit_code_cancelled() {
    assert_eq!(CrabError::Cancelled.exit_code(), 10);
}

#[test]
fn exit_code_general_user_errors() {
    assert_eq!(CrabError::Protocol("x".into()).exit_code(), 1);
    assert_eq!(CrabError::NotFound { path: "p".into() }.exit_code(), 1);
    assert_eq!(
        CrabError::InsufficientSpace {
            needed: 1,
            available: 0
        }
        .exit_code(),
        1
    );
    assert_eq!(
        CrabError::Throttled {
            retry_after: None,
            source: None,
        }
        .exit_code(),
        1
    );
    assert_eq!(CrabError::StagingLocked { holder_pid: None }.exit_code(), 1);
}

#[test]
fn exit_code_lfs_object_corrupt() {
    let err = CrabError::LfsObjectCorrupt {
        oid: "abc123".into(),
    };
    assert_eq!(err.exit_code(), 4);
}

#[test]
fn exit_code_lfs_general_errors() {
    assert_eq!(
        CrabError::InvalidLfsPointer {
            reason: "bad oid".into()
        }
        .exit_code(),
        1
    );
    assert_eq!(
        CrabError::LfsObjectMissing {
            oid: "abc123".into()
        }
        .exit_code(),
        1
    );
    assert_eq!(
        CrabError::LfsLockConflict {
            path: "model.bin".into(),
            owner: "alice".into()
        }
        .exit_code(),
        1
    );
    assert_eq!(
        CrabError::LfsTransferProtocol("bad json".into()).exit_code(),
        1
    );
    assert_eq!(
        CrabError::LfsMigrationFailed {
            reason: "dirty tree".into()
        }
        .exit_code(),
        1
    );
}

// --- code() tests ---

#[test]
fn code_returns_expected_codes() {
    assert_eq!(
        CrabError::NetworkTransient(object_store::Error::Generic {
            store: "test",
            source: "net".into(),
        })
        .code(),
        "CRAB-E0001"
    );
    assert_eq!(
        CrabError::Throttled {
            retry_after: None,
            source: None,
        }
        .code(),
        "CRAB-E0002"
    );
    assert_eq!(
        CrabError::CasConflict {
            path: "p".into(),
            expected_etag: None,
        }
        .code(),
        "CRAB-E0010"
    );
    assert_eq!(
        CrabError::FileChangedDuringStaging {
            path: "model.bin".into(),
            first_hash: "aaa".into(),
            second_hash: "bbb".into(),
            first_size: 1,
            second_size: 2,
        }
        .code(),
        "CRAB-E0089"
    );
    assert_eq!(CrabError::Cancelled.code(), "CRAB-E0090");
    assert_eq!(
        CrabError::PushIntegrationFailed {
            command: "git pull --rebase --autostash origin main".into(),
            message: "CONFLICT".into(),
        }
        .code(),
        "CRAB-E0097"
    );
    assert_eq!(CrabError::Internal("x".into()).code(), "CRAB-E0099");
    assert_eq!(
        CrabError::CacheService {
            reason: "timeout".into()
        }
        .code(),
        "CRAB-E0110"
    );
}

#[test]
fn code_all_start_with_crab_e() {
    let variants: Vec<CrabError> = all_variants();
    for err in &variants {
        let c = err.code();
        assert!(
            c.starts_with("CRAB-E"),
            "code for {err} should start with CRAB-E, got {c}"
        );
    }
}

// --- category() tests ---

#[test]
fn category_transient() {
    assert_eq!(
        CrabError::NetworkTransient(object_store::Error::Generic {
            store: "test",
            source: "net".into(),
        })
        .category(),
        ErrorCategory::Transient
    );
    assert_eq!(
        CrabError::Throttled {
            retry_after: None,
            source: None,
        }
        .category(),
        ErrorCategory::Transient
    );
}

#[test]
fn category_conflict() {
    assert_eq!(
        CrabError::CasConflict {
            path: "p".into(),
            expected_etag: None,
        }
        .category(),
        ErrorCategory::Conflict
    );
    assert_eq!(
        CrabError::NonFastForward {
            ref_name: "r".into(),
            have: "a".into(),
            want: "b".into(),
        }
        .category(),
        ErrorCategory::Conflict
    );
    assert_eq!(
        CrabError::FileChangedDuringStaging {
            path: "model.bin".into(),
            first_hash: "aaa".into(),
            second_hash: "bbb".into(),
            first_size: 1,
            second_size: 2,
        }
        .category(),
        ErrorCategory::Conflict
    );
    assert_eq!(
        CrabError::PushIntegrationFailed {
            command: "git pull --rebase --autostash origin main".into(),
            message: "CONFLICT".into(),
        }
        .category(),
        ErrorCategory::Conflict
    );
}

#[test]
fn category_permanent() {
    assert_eq!(
        CrabError::NotFound { path: "p".into() }.category(),
        ErrorCategory::Permanent
    );
    assert_eq!(
        CrabError::NoCredentials.category(),
        ErrorCategory::Permanent
    );
    assert_eq!(
        CrabError::BeyondShallowBoundary { oid: "x".into() }.category(),
        ErrorCategory::Permanent
    );
}

#[test]
fn category_lfs() {
    assert_eq!(
        CrabError::InvalidLfsPointer {
            reason: "bad".into()
        }
        .category(),
        ErrorCategory::Lfs
    );
    assert_eq!(
        CrabError::LfsLockConflict {
            path: "f".into(),
            owner: "o".into(),
        }
        .category(),
        ErrorCategory::Lfs
    );
}

#[test]
fn category_cancelled() {
    assert_eq!(CrabError::Cancelled.category(), ErrorCategory::Cancelled);
}

// --- is_retryable() tests ---

#[test]
fn is_retryable_true_variants() {
    assert!(
        CrabError::NetworkTransient(object_store::Error::Generic {
            store: "test",
            source: "net".into(),
        })
        .is_retryable()
    );
    assert!(
        CrabError::Throttled {
            retry_after: None,
            source: None,
        }
        .is_retryable()
    );
    assert!(
        CrabError::CasConflict {
            path: "p".into(),
            expected_etag: None,
        }
        .is_retryable()
    );
    assert!(
        CrabError::PushLockHeld {
            ref_name: "refs/heads/main".into(),
            holder: "agent-a".into(),
            expires_at_unix: Some(120),
        }
        .is_retryable()
    );
    assert!(CrabError::StagingLocked { holder_pid: None }.is_retryable());
}

#[test]
fn is_retryable_false_for_others() {
    assert!(!CrabError::Cancelled.is_retryable());
    assert!(!CrabError::Internal("x".into()).is_retryable());
    assert!(
        !CrabError::PushIntegrationFailed {
            command: "git pull --rebase --autostash origin main".into(),
            message: "CONFLICT".into(),
        }
        .is_retryable()
    );
    assert!(!CrabError::NotFound { path: "p".into() }.is_retryable());
    assert!(!CrabError::NoCredentials.is_retryable());
    assert!(
        !CrabError::FileChangedDuringStaging {
            path: "model.bin".into(),
            first_hash: "aaa".into(),
            second_hash: "bbb".into(),
            first_size: 1,
            second_size: 2,
        }
        .is_retryable()
    );
}

// --- details_json() tests ---

#[test]
fn details_json_null_for_unit_variants() {
    assert!(CrabError::NoCredentials.details_json().is_null());
    assert!(CrabError::Cancelled.details_json().is_null());
}

#[test]
fn details_json_struct_fields() {
    let err = CrabError::NonFastForward {
        ref_name: "refs/heads/main".into(),
        have: "aaa".into(),
        want: "bbb".into(),
    };
    let d = err.details_json();
    assert_eq!(d["ref_name"], "refs/heads/main");
    assert_eq!(d["have"], "aaa");
    assert_eq!(d["want"], "bbb");

    let err = CrabError::FileChangedDuringStaging {
        path: "model.bin".into(),
        first_hash: "aaa".into(),
        second_hash: "bbb".into(),
        first_size: 1,
        second_size: 2,
    };
    let d = err.details_json();
    assert_eq!(d["path"], "model.bin");
    assert_eq!(d["first_hash"], "aaa");
    assert_eq!(d["second_hash"], "bbb");
    assert_eq!(d["first_size"], 1);
    assert_eq!(d["second_size"], 2);

    let err = CrabError::PushIntegrationFailed {
        command: "git pull --rebase --autostash origin main".into(),
        message: "CONFLICT".into(),
    };
    let d = err.details_json();
    assert_eq!(d["command"], "git pull --rebase --autostash origin main");
    assert_eq!(d["message"], "CONFLICT");
}

#[test]
fn details_json_numeric_fields() {
    let err = CrabError::InsufficientSpace {
        needed: 1024,
        available: 512,
    };
    let d = err.details_json();
    assert_eq!(d["needed"], 1024);
    assert_eq!(d["available"], 512);
}

#[test]
fn details_json_optional_field() {
    let err = CrabError::Throttled {
        retry_after: Some(Duration::from_millis(500)),
        source: None,
    };
    let d = err.details_json();
    assert_eq!(d["retry_after_ms"], 500);
}

// --- IncompleteShardReconstruction catalog invariants ---

#[test]
fn incomplete_shard_reconstruction_error_catalog() {
    // With a path — the default rendering includes the path fragment.
    let err = CrabError::IncompleteShardReconstruction {
        file_hash: "abc".into(),
        path: Some("dir/file.bin".into()),
        uncovered_chunks: 3,
        example_chunk_hash: "def".into(),
        example_chunk_index: 42,
    };
    assert_eq!(err.code(), "CRAB-E0085");
    assert_eq!(err.category(), ErrorCategory::Integrity);
    assert!(!err.is_retryable());
    assert_eq!(err.exit_code(), 4);

    let rendered = err.to_string();
    assert!(
        rendered.contains("abc"),
        "display missing file_hash: {rendered}"
    );
    assert!(
        rendered.contains("42"),
        "display missing example_chunk_index: {rendered}"
    );
    assert!(
        rendered.contains("(path dir/file.bin)"),
        "display missing path fragment: {rendered}"
    );

    // Without a path — catalog invariants unchanged; path fragment absent.
    let err_no_path = CrabError::IncompleteShardReconstruction {
        file_hash: "abc".into(),
        path: None,
        uncovered_chunks: 3,
        example_chunk_hash: "def".into(),
        example_chunk_index: 42,
    };
    assert_eq!(err_no_path.code(), "CRAB-E0085");
    assert_eq!(err_no_path.category(), ErrorCategory::Integrity);
    assert!(!err_no_path.is_retryable());
    assert_eq!(err_no_path.exit_code(), 4);

    let details = err_no_path.details_json();
    assert_eq!(details["file_hash"], "abc");
    assert_eq!(details["uncovered_chunks"], 3);
    assert_eq!(details["example_chunk_index"], 42);
    assert_eq!(details["example_chunk_hash"], "def");
    assert!(details["path"].is_null());

    let rendered_no_path = err_no_path.to_string();
    assert!(
        !rendered_no_path.contains("(path"),
        "display should omit path fragment when path is None: {rendered_no_path}"
    );
}

// --- workflow variant coverage ---

/// Every new workflow variant gets its own sequential code in the
/// `E02xx` range. A regression here (duplicate or missing code)
/// would silently break downstream tooling that pivots on the code.
#[test]
fn workflow_variants_have_unique_codes() {
    // These are the formatted codes, appended sequentially to the
    // existing catalog. The E0200..E0234 range is treated as a
    // decimal-formatted sequence, not a hex one.
    let expected: Vec<&'static str> = vec![
        "CRAB-E0200",
        "CRAB-E0201",
        "CRAB-E0202",
        "CRAB-E0203",
        "CRAB-E0204",
        "CRAB-E0205",
        "CRAB-E0206",
        "CRAB-E0207",
        "CRAB-E0208",
        "CRAB-E0209",
        "CRAB-E0210",
        "CRAB-E0211",
        "CRAB-E0212",
        "CRAB-E0213",
        "CRAB-E0214",
        "CRAB-E0215",
        "CRAB-E0216",
        "CRAB-E0217",
        "CRAB-E0218",
        "CRAB-E0219",
        "CRAB-E0220",
        "CRAB-E0221",
        "CRAB-E0222",
        "CRAB-E0223",
        "CRAB-E0224",
        "CRAB-E0225",
        "CRAB-E0226",
        "CRAB-E0227",
        "CRAB-E0228",
        "CRAB-E0229",
        "CRAB-E0230",
        "CRAB-E0231",
        "CRAB-E0232",
        "CRAB-E0233",
        "CRAB-E0234",
        "CRAB-E0240",
        "CRAB-E0241",
        "CRAB-E0242",
        "CRAB-E0243",
        "CRAB-E0244",
        "CRAB-E0245",
        "CRAB-E0246",
        "CRAB-E0247",
        "CRAB-E0248",
    ];

    let variants = all_variants();
    let observed: std::collections::HashSet<&str> = variants
        .iter()
        .map(|e| e.code())
        .filter(|c| c.starts_with("CRAB-E02"))
        .collect();

    for want in &expected {
        assert!(
            observed.contains(want),
            "missing workflow code {want}; present codes: {observed:?}"
        );
    }

    // Uniqueness: each workflow code appears on exactly one variant.
    let mut seen = std::collections::HashSet::new();
    for err in &variants {
        let c = err.code();
        if c.starts_with("CRAB-E02") {
            assert!(seen.insert(c), "duplicate workflow code {c}");
        }
    }
}

#[test]
fn workflow_variants_classify_into_expected_categories() {
    assert_eq!(
        CrabError::WorkflowParse {
            path: PathBuf::from("w.yaml"),
            source: serde_yaml::from_str::<serde_yaml::Value>(":\n  -").unwrap_err(),
        }
        .category(),
        ErrorCategory::Config,
    );
    assert_eq!(
        CrabError::StageExecFailed {
            stage: "s".into(),
            exit_code: 1,
        }
        .category(),
        ErrorCategory::Permanent,
    );
    assert_eq!(
        CrabError::StageOverwriteConflict {
            stage: "s".into(),
            path: PathBuf::from("out"),
            reason: "conflict",
        }
        .category(),
        ErrorCategory::Conflict,
    );
    assert_eq!(
        CrabError::WorkflowJournalCorrupt {
            run_id: "r".into(),
            detail: "d".into(),
        }
        .category(),
        ErrorCategory::Integrity,
    );
    assert_eq!(
        CrabError::StageExecTimeout {
            stage: "s".into(),
            elapsed_ms: 1000,
        }
        .category(),
        ErrorCategory::Transient,
    );
    assert_eq!(
        CrabError::WorkflowJournalOpen {
            path: PathBuf::from("j.db"),
            source: rusqlite::Error::InvalidQuery,
        }
        .category(),
        ErrorCategory::Transport,
    );
}

#[test]
fn workflow_variants_details_json() {
    let err = CrabError::StageOutTooLarge {
        stage: "train".into(),
        path: PathBuf::from("out/model.bin"),
        size: 2_000_000,
        limit: 1_000_000,
    };
    let d = err.details_json();
    assert_eq!(d["stage"], "train");
    assert_eq!(d["path"], "out/model.bin");
    assert_eq!(d["size"], 2_000_000);
    assert_eq!(d["limit"], 1_000_000);

    let drift = CrabError::WorkflowResumeFilesystemDrift {
        stage: "train".into(),
        expected: "blake3:abc".into(),
        observed: "blake3:def".into(),
    };
    let d = drift.details_json();
    assert_eq!(d["stage"], "train");
    assert_eq!(d["expected"], "blake3:abc");
    assert_eq!(d["observed"], "blake3:def");

    // Unit variants serialize as null so they round-trip to an
    // omitted `details` key in the JSON envelope.
    assert!(CrabError::WorkflowDisabled.details_json().is_null());
    assert!(
        CrabError::StageRemoteExecutionUnsupported
            .details_json()
            .is_null()
    );

    // `StageHermeticNotImplemented` carries the offending stage
    // name so structured-output consumers can surface it directly.
    let hnm = CrabError::StageHermeticNotImplemented {
        stage: "train".into(),
    };
    let d = hnm.details_json();
    assert_eq!(d["stage"], "train");

    // Lock timeout carries an optional PID.
    let lt = CrabError::WorkflowLockTimeout {
        held_by: Some(4321),
        waited_ms: 30_000,
    };
    let d = lt.details_json();
    assert_eq!(d["held_by"], 4321);
    assert_eq!(d["waited_ms"], 30_000);
}

/// Helper: one instance of every `CrabError` variant for exhaustive tests.
fn all_variants() -> Vec<CrabError> {
    vec![
        CrabError::from(crab_read::ReadError::availability(CrabError::NoCredentials)),
        CrabError::OriginIntegrity {
            path: "p".into(),
            source: crab_cache::CacheError::CorruptObject {
                path: "p".into(),
                reason: "r".into(),
            },
        },
        CrabError::NetworkTransient(object_store::Error::Generic {
            store: "test",
            source: "net".into(),
        }),
        CrabError::Throttled {
            retry_after: None,
            source: None,
        },
        CrabError::CasConflict {
            path: "p".into(),
            expected_etag: None,
        },
        CrabError::NonFastForward {
            ref_name: "r".into(),
            have: "a".into(),
            want: "b".into(),
        },
        CrabError::RefAlreadyExists { name: "r".into() },
        CrabError::PushLockHeld {
            ref_name: "r".into(),
            holder: "h".into(),
            expires_at_unix: None,
        },
        CrabError::FileChangedDuringStaging {
            path: "model.bin".into(),
            first_hash: "aaa".into(),
            second_hash: "bbb".into(),
            first_size: 1,
            second_size: 2,
        },
        CrabError::CorruptObject {
            path: "p".into(),
            reason: "r".into(),
        },
        CrabError::ChunkNotFound { hash: "h".into() },
        CrabError::NotFound { path: "p".into() },
        CrabError::Forbidden { path: "p".into() },
        CrabError::NoCredentials,
        CrabError::InsufficientSpace {
            needed: 1,
            available: 0,
        },
        CrabError::AuthFailed { path: "p".into() },
        CrabError::AuthExpired { path: "p".into() },
        CrabError::Configuration {
            key: "k".into(),
            origin: "o".into(),
        },
        CrabError::IncompatibleFormat {
            required: "2".into(),
            found: "1".into(),
        },
        CrabError::Protocol("x".into()),
        CrabError::Io(std::io::Error::new(std::io::ErrorKind::Other, "x")),
        CrabError::Storage(object_store::Error::Generic {
            store: "test",
            source: "s".into(),
        }),
        CrabError::StagingCorrupt("bad".into()),
        CrabError::StagingLocked { holder_pid: None },
        CrabError::HashMismatch {
            requested: "a".into(),
            actual: "b".into(),
        },
        CrabError::CrcMismatch {
            segment_id: 0,
            offset: 0,
        },
        CrabError::PackIntegrity {
            expected: "a".into(),
            computed: "b".into(),
        },
        CrabError::IncompleteShardReconstruction {
            file_hash: "f".into(),
            path: Some("dir/file.bin".into()),
            uncovered_chunks: 1,
            example_chunk_hash: "c".into(),
            example_chunk_index: 0,
        },
        CrabError::BeyondShallowBoundary { oid: "x".into() },
        CrabError::PackTooLarge {
            size: 3 * 1024 * 1024 * 1024,
            limit: 2 * 1024 * 1024 * 1024,
        },
        CrabError::PushIntegrationFailed {
            command: "git pull --rebase --autostash origin main".into(),
            message: "CONFLICT (content): Merge conflict".into(),
        },
        CrabError::Cancelled,
        CrabError::Internal("bug".into()),
        CrabError::InvalidLfsPointer {
            reason: "bad".into(),
        },
        CrabError::LfsObjectCorrupt {
            oid: "abc123".into(),
        },
        CrabError::LfsObjectMissing {
            oid: "abc123".into(),
        },
        CrabError::LfsLockConflict {
            path: "f".into(),
            owner: "o".into(),
        },
        CrabError::LfsTransferProtocol("bad".into()),
        CrabError::LfsMigrationFailed {
            reason: "dirty".into(),
        },
        CrabError::CacheService {
            reason: "timeout".into(),
        },
        CrabError::ImportSourceMustBeRaw {
            url: "crab://bucket/repo".into(),
        },
        CrabError::ImportSchemeMismatch {
            from_scheme: "s3".into(),
            to_scheme: "az".into(),
        },
        CrabError::ImportPlanMismatch {
            recorded: "a".into(),
            provided: "b".into(),
        },
        CrabError::ImportVersioningUnavailable {
            url: "s3://bucket/prefix".into(),
        },
        CrabError::ImportCommitCeilingExceeded {
            planned: 150_000,
            ceiling: 100_000,
        },
        CrabError::ImportInvalidHistoryRange {
            since: "2025-02-01T00:00:00Z".into(),
            until: "2025-01-01T00:00:00Z".into(),
        },
        CrabError::ImportTargetNotEmpty {
            path: "./repo".into(),
        },
        CrabError::ImportMissingGitIdentity,
        CrabError::ImportRemoteExists {
            existing_url: "https://old.example/repo".into(),
            new_url: "crab://bucket/repo".into(),
        },
        CrabError::WorkflowParse {
            path: PathBuf::from("workflow.yaml"),
            source: serde_yaml::from_str::<serde_yaml::Value>(":\n  -").unwrap_err(),
        },
        CrabError::WorkflowCycle {
            stages: vec!["a".into(), "b".into(), "a".into()],
        },
        CrabError::WorkflowUndefinedOut {
            consumer: "train".into(),
            out: "dataset".into(),
        },
        CrabError::WorkflowStageNameInvalid {
            name: "bad name".into(),
            reason: "whitespace not allowed",
        },
        CrabError::WorkflowDiscoveryAmbiguous {
            candidates: vec![
                PathBuf::from("a/workflow.yaml"),
                PathBuf::from("b/workflow.yaml"),
            ],
        },
        CrabError::StageDepMissing {
            stage: "train".into(),
            path: PathBuf::from("data/input.csv"),
        },
        CrabError::StageDepMalformed {
            stage: "train".into(),
            path: PathBuf::from("data/input.csv"),
            reason: "not utf-8",
        },
        CrabError::StageOutMalformed {
            stage: "train".into(),
            path: PathBuf::from("out/model.bin"),
            reason: "zero bytes",
        },
        CrabError::StageOutTooLarge {
            stage: "train".into(),
            path: PathBuf::from("out/model.bin"),
            size: 2_000_000,
            limit: 1_000_000,
        },
        CrabError::StageOutCountExceeded {
            stage: "sweep".into(),
            count: 1024,
            limit: 256,
        },
        CrabError::StageEnvMissing {
            stage: "train".into(),
            var: "OPENAI_API_KEY".into(),
        },
        CrabError::StageExecFailed {
            stage: "train".into(),
            exit_code: 1,
        },
        CrabError::StageExecSignaled {
            stage: "train".into(),
            signal: 9,
        },
        CrabError::StageExecTimeout {
            stage: "train".into(),
            elapsed_ms: 60_000,
        },
        CrabError::StageDiskFull {
            stage: "train".into(),
            path: PathBuf::from("/tmp/out"),
        },
        CrabError::StageCacheMiss {
            stage: "train".into(),
            reason: "cold cache".into(),
        },
        CrabError::StageRetryExhausted {
            stage: "train".into(),
            attempts: 3,
        },
        CrabError::StageOverwriteConflict {
            stage: "train".into(),
            path: PathBuf::from("out/model.bin"),
            reason: "different content",
        },
        CrabError::StageSideEffectsRetryLimit {
            stage: "publish".into(),
        },
        CrabError::StageSideEffectHookFailed {
            stage: "notify".into(),
            exit_code: 1,
        },
        CrabError::LockfileStale {
            stage: "train".into(),
        },
        CrabError::LockfileCanonicalizationFailed {
            path: PathBuf::from("workflow.lock"),
            source: serde_yaml::from_str::<serde_yaml::Value>(":\n  -").unwrap_err(),
        },
        CrabError::LockfileMergeConflict {
            path: PathBuf::from("workflow.lock"),
        },
        CrabError::ExperimentNotFound {
            id: "exp-42".into(),
        },
        CrabError::ExperimentCollision {
            id: "exp-42".into(),
        },
        CrabError::MetricsSchemaMismatch {
            path: PathBuf::from("metrics.json"),
            source: serde_json::from_str::<serde_json::Value>("not json").unwrap_err(),
        },
        CrabError::WorkflowJournalOpen {
            path: PathBuf::from("journal.db"),
            source: rusqlite::Error::InvalidQuery,
        },
        CrabError::WorkflowJournalCorrupt {
            run_id: "run-1".into(),
            detail: "unexpected column".into(),
        },
        CrabError::WorkflowJournalSchemaNewer {
            run_id: "run-1".into(),
            found: 5,
            supported: 3,
        },
        CrabError::WorkflowResumeFilesystemDrift {
            stage: "train".into(),
            expected: "blake3:abc".into(),
            observed: "blake3:def".into(),
        },
        CrabError::WorkflowStateTransitionIllegal {
            stage: "train".into(),
            from: "completed".into(),
            to: "pending".into(),
        },
        CrabError::WorkflowLockTimeout {
            held_by: Some(4321),
            waited_ms: 30_000,
        },
        CrabError::WorkflowDisabled,
        CrabError::WorkflowHermeticViolation {
            stage: "train".into(),
            path: PathBuf::from("/etc/passwd"),
        },
        CrabError::CacheEntrySchemaNewer {
            stage_hash: "abc123".into(),
            found: 9,
            supported: 4,
        },
        CrabError::StageRemoteExecutionUnsupported,
        CrabError::StageHermeticNotImplemented {
            stage: "train".into(),
        },
        CrabError::WorkflowDuplicateOutput {
            first: "clean".into(),
            second: "transform".into(),
            path: PathBuf::from("data/clean.parquet"),
        },
        CrabError::WorkflowExperimentIdInvalid {
            raw: "not-a-uuid".into(),
            reason: "invalid format",
        },
        CrabError::WorkflowExperimentMetadataSchemaNewer {
            id: "exp-1".into(),
            found: 5,
            supported: 3,
        },
        CrabError::CacheEntryCorrupt {
            stage_hash: "abc123".into(),
            path: "model.bin".into(),
            expected: "b3:expected".into(),
            actual: "b3:actual".into(),
        },
        CrabError::CacheEntryHashMismatch {
            manifest_hash: "b3:manifest".into(),
            local_hash: "b3:local".into(),
        },
        CrabError::RemoteCacheReadonly,
        CrabError::WorkflowValidationError {
            field: "stage 'train' retry.max_attempts".into(),
            value: "0".into(),
            expected: "integer >= 1".into(),
        },
        CrabError::WorkflowSelfLoop {
            stage: "train".into(),
            path: PathBuf::from("data.csv"),
        },
        CrabError::JournalDiskFull {
            path: PathBuf::from("/tmp/journal.db"),
        },
        CrabError::WorkflowTemplateUndefined {
            key: "model.lr".into(),
            field: "cmd".into(),
            stage: "train".into(),
        },
        CrabError::WorkflowForeachEmpty {
            stage: "preprocess".into(),
        },
        CrabError::WorkflowMatrixEmpty {
            stage: "train".into(),
            variable: "dataset".into(),
        },
        CrabError::TierLifecycleConflict {
            prefix: ".crab/xorbs/".into(),
            existing_id: "crab-ia-30".into(),
            new_id: "crab-ia-60".into(),
        },
        CrabError::TierApplyUnauthorized {
            required_permission: "s3:PutLifecycleConfiguration".into(),
        },
        CrabError::TierProviderUnsupported {
            provider: "r2".into(),
        },
        CrabError::ArchiveRestoreRequired {
            xorb: "abc123".into(),
            class: "GlacierDeepArchive".into(),
            estimated_eta: Some("2026-04-01T12:00:00Z".into()),
        },
        CrabError::ArchiveRestoreTimeout {
            xorb: "abc123".into(),
            class: "GlacierFlexible".into(),
            elapsed_secs: 21600,
        },
        CrabError::RestoreTierUnsupported {
            tier: "Expedited".into(),
            class: "GlacierDeepArchive".into(),
            supported: vec!["Standard".into(), "Bulk".into()],
        },
        CrabError::GcEarlyDeleteBlocked {
            class: "Standard-IA".into(),
            age_days: 15,
            min_days: 30,
            penalty_usd: "1.23".into(),
        },
        CrabError::ObjectLockedRetention {
            path: ".crab/xorbs/abc123".into(),
            until: "2026-12-31T00:00:00Z".into(),
        },
        CrabError::GcPartialFailure {
            objects_deleted: 3,
            delete_failures: 1,
            reconciliation_failed: false,
            source: Box::new(CrabError::Internal("delete failed".into())),
        },
        CrabError::OptimizeXorbsProfileOutOfRange {
            name: "custom".into(),
            bytes: 3_221_225_472,
        },
        CrabError::OptimizeXorbsCorruptSource {
            xorb: "def456".into(),
        },
        CrabError::OptimizeXorbsAlreadyInProgress {
            pid: 12345,
            started_at: "2026-03-15T10:00:00Z".into(),
        },
        CrabError::ConcurrentMaintenance { other: "gc" },
        CrabError::CostPricingMissing {
            provider: "aws".into(),
            region: "ap-southeast-3".into(),
        },
        CrabError::CostInventoryReportStale {
            provider: "aws".into(),
            report_at: "2026-01-01T00:00:00Z".into(),
            max_hours: 48,
        },
    ]
}

#[test]
fn hint_returns_none_for_storage_economy_variants() {
    let cases: Vec<CrabError> = vec![
        CrabError::TierLifecycleConflict {
            prefix: ".crab/xorbs/".into(),
            existing_id: "crab-ia".into(),
            new_id: "crab-ia-v2".into(),
        },
        CrabError::ArchiveRestoreRequired {
            xorb: "abc".into(),
            class: "Glacier".into(),
            estimated_eta: None,
        },
        CrabError::OptimizeXorbsProfileOutOfRange {
            name: "ml".into(),
            bytes: 3_000_000_000,
        },
        CrabError::CostPricingMissing {
            provider: "aws".into(),
            region: "us-east-1".into(),
        },
    ];
    for err in &cases {
        assert_eq!(err.hint(), None, "hint() should be None for {}", err.code());
        assert_eq!(
            err.docs_anchor(),
            None,
            "docs_anchor() should be None for {}",
            err.code()
        );
    }
}

#[test]
fn setup_failures_have_actionable_help() {
    let cases = [
        CrabError::NotFound {
            path: "team/models/layout".into(),
        },
        CrabError::Forbidden {
            path: "team/models/layout".into(),
        },
        CrabError::NoCredentials,
        CrabError::AuthExpired {
            path: "team/models/layout".into(),
        },
        CrabError::Configuration {
            key: "remote".into(),
            origin: "crab.toml".into(),
        },
    ];

    for err in &cases {
        assert!(err.hint().is_some(), "{} should have a hint", err.code());
        assert!(
            err.docs_anchor().is_some(),
            "{} should have a docs path",
            err.code()
        );
    }
}

// --- gitoxide surface wrappers ---
//
// Every new `Gix*` variant wraps a `gix-*` error via `#[from]`.
// The tests below assert two guarantees:
//
//   1. Display renders with the `"gix <crate>: <inner>"` prefix
//      declared by the `#[error]` attribute, and includes the
//      wrapped error's message (so the source chain is visible
//      in logs).
//   2. `std::error::Error::source()` returns `Some(_)` pointing
//      at the wrapped gix error, proving the chain is preserved
//      for programmatic branching (downcast).
//
// Each test constructs a minimal, real instance of the wrapped
// gix error via a public constructor — no `Debug`-only hacks.

/// Assert the wrapped error surfaces through `Error::source()`
/// with the expected concrete type.
fn assert_source_is<T: std::error::Error + 'static>(err: &CrabError) {
    let src =
        std::error::Error::source(err).expect("wrapped gix error should be exposed via source()");
    assert!(
        src.downcast_ref::<T>().is_some(),
        "source() should downcast to the wrapped gix type ({}); got: {src}",
        std::any::type_name::<T>()
    );
}

#[test]
fn git_walk_preserves_lookup_source_and_scan_outcomes() {
    let error: CrabError = crab_git::walk::WalkError::Git {
        operation: "read pointer candidate".to_owned(),
        source: Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )),
    }
    .into();
    let CrabError::Io(wrapper) = &error else {
        panic!("expected retained I/O source")
    };
    let walk = wrapper
        .get_ref()
        .unwrap()
        .downcast_ref::<crab_git::walk::WalkError>()
        .unwrap();
    let source = std::error::Error::source(walk)
        .unwrap()
        .downcast_ref::<std::io::Error>()
        .unwrap();
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(error.code(), "CRAB-E0070");
    assert!(matches!(
        CrabError::from(crab_git::walk::WalkError::Cancelled),
        CrabError::Cancelled
    ));
    assert!(matches!(
        CrabError::from(crab_git::walk::WalkError::LookupLimitExceeded { maximum: 10 }),
        CrabError::Protocol(_)
    ));
}

#[test]
fn gix_ref_display_and_source() {
    // `file::find::Error::ReadFileContents` carries a concrete
    // `io::Error` plus a path — constructable in plain code.
    let inner = gix_ref::file::find::Error::ReadFileContents {
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        path: std::path::PathBuf::from("refs/heads/main"),
    };
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix ref: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0600");
    assert_source_is::<gix_ref::file::find::Error>(&err);
}

#[test]
fn gix_object_display_and_source() {
    // A genuine `gix_object::decode::Error` comes out of parsing
    // garbage bytes as a commit.
    let inner = gix_object::CommitRef::from_bytes(b"not a commit", gix_hash::Kind::Sha1)
        .expect_err("parsing garbage as a commit must fail");
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix object: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0601");
    assert_source_is::<gix_object::decode::Error>(&err);
}

#[test]
fn gix_pack_display_and_source() {
    let inner = gix_pack::data::decode::Error::OutOfMemory;
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix pack: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0602");
    assert_source_is::<gix_pack::data::decode::Error>(&err);
}

#[test]
fn pack_and_repack_preserve_corrupt_index_diagnostics() {
    use crab_git::pack_locator::{PackLocatorError, write_pack_reverse_index};

    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("pack.idx");
    let reverse = dir.path().join("pack.rev");
    std::fs::write(&index, b"not a valid git pack index\n").unwrap();
    for repack in [false, true] {
        let source = write_pack_reverse_index(&index, &reverse).unwrap_err();
        let error = if repack {
            CrabError::from(crab_git::repack::RepackError::Locator { source })
        } else {
            CrabError::from(crab_git::pack::PackError::ReverseIndex { source })
        };
        assert_eq!(error.code(), "CRAB-E0020");
        assert_eq!(crate::core::error_catalog::error_code(&error), error.code());
        assert_eq!(error.exit_code(), 4);
        assert_eq!(error.category(), ErrorCategory::Integrity);
        assert!(!error.is_retryable());
        assert!(
            error
                .to_string()
                .contains("too small for even an empty index")
        );
        assert_source_is::<PackLocatorError>(&error);
        let source = std::error::Error::source(&error).unwrap();
        assert!(matches!(
            source.source().unwrap().downcast_ref(),
            Some(gix_pack::index::init::Error::Corrupt { .. })
        ));
    }
}

#[test]
fn pack_locator_io_retains_kind_and_typed_cause() {
    use crab_git::pack_locator::{PackLocatorError, write_pack_reverse_index};

    let dir = tempfile::tempdir().unwrap();
    let missing = write_pack_reverse_index(
        &dir.path().join("missing.idx"),
        &dir.path().join("pack.rev"),
    )
    .unwrap_err();
    let denied = PackLocatorError::ReverseIndexIo {
        path: dir.path().join("denied.rev"),
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
    };
    for (source, kind) in [
        (missing, std::io::ErrorKind::NotFound),
        (denied, std::io::ErrorKind::PermissionDenied),
    ] {
        let error = CrabError::from(source);
        let CrabError::Io(wrapper) = &error else {
            panic!("expected I/O classification: {error}");
        };
        assert_eq!(wrapper.kind(), kind);
        assert!(wrapper.get_ref().unwrap().is::<PackLocatorError>());
    }
}

#[test]
fn pack_index_checksum_distinguishes_interruption_from_corruption() {
    use crab_git::pack_locator::PackLocatorError;
    use gix_pack::index::verify::checksum::Error;

    let interrupted = CrabError::from(PackLocatorError::IndexChecksum {
        path: "pack.idx".into(),
        source: Error::Interrupted,
    });
    assert!(matches!(interrupted, CrabError::Cancelled));
    let error = CrabError::from(PackLocatorError::IndexChecksum {
        path: "pack.idx".into(),
        source: Error::Verify(gix_hash::verify::Error {
            actual: gix_hash::ObjectId::from_bytes_or_panic(&[1; 20]),
            expected: gix_hash::ObjectId::from_bytes_or_panic(&[2; 20]),
        }),
    });
    assert_eq!(error.code(), "CRAB-E0020");
    assert_source_is::<PackLocatorError>(&error);
    let source = std::error::Error::source(&error).unwrap();
    assert!(matches!(
        source.source().unwrap().downcast_ref(),
        Some(Error::Verify(_))
    ));
}

#[test]
fn gix_transport_display_and_source() {
    let inner = gix_transport::client::Error::MissingHandshake;
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix transport: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0603");
    assert_source_is::<gix_transport::client::Error>(&err);
}

#[test]
fn gix_protocol_display_and_source() {
    let inner = gix_protocol::fetch::Error::ReadRemainingBytes(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "short read",
    ));
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix protocol: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0604");
    assert_source_is::<gix_protocol::fetch::Error>(&err);
}

#[test]
fn gix_filter_handshake_display_and_source() {
    let inner = gix_filter::driver::process::server::handshake::Error::Io(std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "client disconnected",
    ));
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix filter handshake: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0605");
    assert_source_is::<gix_filter::driver::process::server::handshake::Error>(&err);
}

#[test]
fn gix_filter_request_display_and_source() {
    let inner = gix_filter::driver::process::server::next_request::Error::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "eof",
    ));
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix filter request: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0606");
    assert_source_is::<gix_filter::driver::process::server::next_request::Error>(&err);
}

#[test]
fn gix_worktree_display_and_source() {
    let inner = gix_worktree_state::checkout::Error::IllformedUtf8 {
        path: b"bad\xffpath".as_slice().into(),
    };
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix worktree: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0607");
    assert_source_is::<gix_worktree_state::checkout::Error>(&err);
}

#[test]
fn gix_config_display_and_source() {
    // Unterminated section header is a reliable parse failure.
    let inner = gix_config::parse::Events::from_bytes_owned(b"[section", None)
        .expect_err("malformed config must fail to parse");
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix config: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0608");
    assert_source_is::<gix_config::parse::Error>(&err);
}

#[test]
fn gix_credentials_display_and_source() {
    let inner = gix_credentials::protocol::Error::UrlMissing;
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix credentials: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E0609");
    assert_source_is::<gix_credentials::protocol::Error>(&err);
}

#[test]
fn gix_status_display_and_source() {
    let inner = gix_status::index_as_worktree::Error::IllformedUtf8;
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix status: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E060A");
    assert_source_is::<gix_status::index_as_worktree::Error>(&err);
}

#[test]
fn gix_revwalk_display_and_source() {
    // `insert_parents::Error::Decode` wraps a `gix_object::decode::Error`,
    // which we can construct the same way as the `GixObject` test.
    let inner_decode = gix_object::CommitRef::from_bytes(b"not a commit", gix_hash::Kind::Sha1)
        .expect_err("parsing garbage must fail");
    let inner: gix_revwalk::graph::insert_parents::Error = inner_decode.into();
    let err: CrabError = inner.into();
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("gix revwalk: "),
        "unexpected display: {rendered}"
    );
    assert_eq!(err.code(), "CRAB-E060B");
    assert_source_is::<gix_revwalk::graph::insert_parents::Error>(&err);
}

#[test]
fn git_tag_display_and_source() {
    let inner = crab_git::tag::TagPeelError::MissingObject {
        tag_oid: "a".repeat(40),
        object_oid: "b".repeat(40),
    };
    let err: CrabError = inner.into();

    assert!(err.to_string().starts_with("git tag discovery: "));
    assert_eq!(err.code(), "CRAB-E060C");
    assert_source_is::<crab_git::tag::TagPeelError>(&err);
}

#[test]
fn git_wrapper_codes_are_in_e06xx_range_and_unique() {
    // Construct one of each via `#[from]` to confirm the code
    // catalog entries line up.
    let variants: Vec<CrabError> = vec![
        gix_ref::file::find::Error::ReadFileContents {
            source: std::io::Error::new(std::io::ErrorKind::Other, "x"),
            path: "refs/heads/main".into(),
        }
        .into(),
        gix_object::CommitRef::from_bytes(b"x", gix_hash::Kind::Sha1)
            .unwrap_err()
            .into(),
        gix_pack::data::decode::Error::OutOfMemory.into(),
        gix_transport::client::Error::MissingHandshake.into(),
        gix_protocol::fetch::Error::ReadRemainingBytes(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "x",
        ))
        .into(),
        gix_filter::driver::process::server::handshake::Error::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "x",
        ))
        .into(),
        gix_filter::driver::process::server::next_request::Error::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "x",
        ))
        .into(),
        gix_worktree_state::checkout::Error::IllformedUtf8 {
            path: b"x".as_slice().into(),
        }
        .into(),
        gix_config::parse::Events::from_bytes_owned(b"[section", None)
            .unwrap_err()
            .into(),
        gix_credentials::protocol::Error::UrlMissing.into(),
        gix_status::index_as_worktree::Error::IllformedUtf8.into(),
        {
            let decode = gix_object::CommitRef::from_bytes(b"x", gix_hash::Kind::Sha1).unwrap_err();
            let walk: gix_revwalk::graph::insert_parents::Error = decode.into();
            walk.into()
        },
        crab_git::tag::TagPeelError::MissingObject {
            tag_oid: "a".repeat(40),
            object_oid: "b".repeat(40),
        }
        .into(),
    ];

    let mut seen = std::collections::HashSet::new();
    for err in &variants {
        let c = err.code();
        assert!(
            c.starts_with("CRAB-E060"),
            "git wrapper code should live in E060x range; got {c}"
        );
        assert!(seen.insert(c), "duplicate code {c} in git wrapper catalog");
    }
    assert_eq!(seen.len(), 13);
}

#[test]
fn managed_repository_diagnostics_are_structured_and_redacted() {
    let err = CrabError::ManagedRepository {
        diagnostic: crab_auth_store::ManagedRepositoryDiagnostic::Forbidden {
            canonical_url: "crab://crab.build/acme/models".to_owned(),
        },
    };

    assert_eq!(err.code(), "CRAB-E0140");
    assert_eq!(err.category(), ErrorCategory::Permanent);
    assert_eq!(err.exit_code(), 7);
    assert!(!err.is_retryable());
    assert_eq!(err.details_json()["kind"], "forbidden");
    let rendered = format!("{err:?} {err}");
    assert!(rendered.contains("crab://crab.build/acme/models"));
    assert!(!rendered.contains("bucket"));
    assert!(!rendered.contains("prefix"));
    assert!(!rendered.contains("token"));
}

#[test]
fn managed_service_unavailable_is_retryable_transient() {
    let err = CrabError::ManagedRepository {
        diagnostic: crab_auth_store::ManagedRepositoryDiagnostic::ServiceUnavailable {
            authority: "crab.build".to_owned(),
        },
    };

    assert_eq!(err.category(), ErrorCategory::Transient);
    assert!(err.is_retryable());
}
