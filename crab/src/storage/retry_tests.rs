use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

fn boxed(msg: &'static str) -> Box<dyn std::error::Error + Send + Sync + 'static> {
    Box::<dyn std::error::Error + Send + Sync>::from(msg)
}

fn transient_err() -> CrabError {
    CrabError::NetworkTransient(object_store::Error::Generic {
        store: "S3",
        source: boxed("connection reset"),
    })
}

#[test]
fn classifies_network_transient_as_transient() {
    assert_eq!(retry_class(&transient_err()), RetryClass::Transient);
}

#[test]
fn hydration_batch_preserves_retry_class_except_writer_replay() {
    for (source, expected) in [
        (transient_err(), RetryClass::Transient),
        (CrabError::NoCredentials, RetryClass::Fatal),
        (
            CrabError::Io(std::io::Error::from(std::io::ErrorKind::Interrupted)),
            RetryClass::Fatal,
        ),
    ] {
        let failure = CrabError::HydrationFailed {
            failed: 1,
            source: std::sync::Arc::new(source),
        };
        assert_eq!(retry_class(&failure), expected);
    }
}

#[test]
fn classifies_non_fast_forward_as_fatal() {
    let err = CrabError::NonFastForward {
        ref_name: "refs/heads/main".into(),
        have: "abc".into(),
        want: "def".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_file_changed_during_staging_as_fatal() {
    let err = CrabError::FileChangedDuringStaging {
        path: "model.bin".into(),
        first_hash: "aaa".into(),
        second_hash: "bbb".into(),
        first_size: 1,
        second_size: 2,
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_push_integration_failed_as_fatal() {
    let err = CrabError::PushIntegrationFailed {
        command: "git pull --rebase --autostash origin main".into(),
        message: "CONFLICT".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_cas_conflict_as_state_dependent() {
    let err = CrabError::CasConflict {
        path: "repo/refs/heads/main".into(),
        expected_etag: None,
    };
    assert_eq!(retry_class(&err), RetryClass::StateDependent);
}

#[test]
fn metadata_decoding_corruption_uses_bounded_integrity_retry() {
    let id = crab_workflow::ExperimentId::new_v7();
    let error =
        CrabError::from(crab_workflow::ExperimentMetadata::from_json(b"invalid", &id).unwrap_err());
    assert_eq!(retry_class(&error), RetryClass::FatalAfterOneRetry);
}

#[test]
fn classifies_corrupt_object_as_fatal_after_one_retry() {
    let err = CrabError::CorruptObject {
        path: "repo/objects/x".into(),
        reason: "hash mismatch".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::FatalAfterOneRetry);
}

#[test]
fn classifies_typed_pack_corruption_as_fatal_after_one_retry() {
    let err = CrabError::from(crab_git::pack_locator::PackLocatorError::IndexOpen {
        path: "pack.idx".into(),
        source: gix_pack::index::init::Error::Corrupt {
            message: "invalid index".into(),
        },
    });
    assert_eq!(retry_class(&err), RetryClass::FatalAfterOneRetry);
}

#[test]
fn classifies_throttled_and_carries_retry_after() {
    let err = CrabError::Throttled {
        retry_after: Some(Duration::from_millis(250)),
        source: None,
    };
    assert_eq!(
        retry_class(&err),
        RetryClass::Throttled {
            retry_after: Some(Duration::from_millis(250))
        }
    );
}

#[test]
fn classifies_io_as_inspect_errno() {
    let err = CrabError::Io(std::io::Error::from(ErrorKind::Interrupted));
    assert_eq!(retry_class(&err), RetryClass::InspectErrno);
}

#[test]
fn classifies_chunk_not_found_as_fatal() {
    let err = CrabError::ChunkNotFound {
        hash: "deadbeef".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_uninitialized_repository_as_fatal() {
    let error = CrabError::RepositoryNotInitialized {
        url: "crab://bucket/repo".into(),
    };

    assert_eq!(retry_class(&error), RetryClass::Fatal);
}

#[test]
fn classifies_storage_generic_as_transient() {
    let err = CrabError::Storage(object_store::Error::Generic {
        store: "S3",
        source: boxed("5xx"),
    });
    assert_eq!(retry_class(&err), RetryClass::Transient);
}

#[test]
fn classifies_storage_precondition_as_state_dependent() {
    let err = CrabError::Storage(object_store::Error::Precondition {
        path: "p".into(),
        source: boxed("if-match failed"),
    });
    assert_eq!(retry_class(&err), RetryClass::StateDependent);
}

#[test]
fn classifies_auth_failed_as_fatal() {
    let err = CrabError::AuthFailed {
        path: "repo/packs/abc".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_auth_expired_as_fatal() {
    let err = CrabError::AuthExpired {
        path: "repo/packs/abc".into(),
    };
    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_managed_service_outage_as_transient() {
    let err = CrabError::ManagedRepository {
        diagnostic: crab_auth_store::ManagedRepositoryDiagnostic::ServiceUnavailable {
            authority: "crab.build".to_owned(),
        },
    };

    assert_eq!(retry_class(&err), RetryClass::Transient);
}

#[tokio::test(start_paused = true)]
async fn retry_succeeds_after_transient_errors() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let result: Result<u32> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n < 2 { Err(transient_err()) } else { Ok(42) }
        }
    })
    .await;

    assert_eq!(result.ok(), Some(42));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn retry_surfaces_fatal_immediately_without_retries() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(CrabError::NonFastForward {
                ref_name: "refs/heads/main".into(),
                have: "a".into(),
                want: "b".into(),
            })
        }
    })
    .await;

    assert!(matches!(result, Err(CrabError::NonFastForward { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn retry_honors_retry_after_as_lower_bound() {
    let policy = RetryPolicy {
        max_attempts: 3,
        base: Duration::from_millis(100),
        cap: Duration::from_secs(10),
    };
    let retry_after = Duration::from_secs(2);
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let start = tokio::time::Instant::now();
    let result: Result<u32> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err(CrabError::Throttled {
                    retry_after: Some(retry_after),
                    source: None,
                })
            } else {
                Ok(7)
            }
        }
    })
    .await;
    let elapsed = start.elapsed();

    assert_eq!(result.ok(), Some(7));
    assert!(
        elapsed >= retry_after,
        "expected at least {retry_after:?} elapsed, got {elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn retry_exhausts_max_attempts_and_returns_last_error() {
    let policy = RetryPolicy {
        max_attempts: 3,
        base: Duration::from_millis(10),
        cap: Duration::from_millis(50),
    };
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(transient_err())
        }
    })
    .await;

    assert!(matches!(result, Err(CrabError::NetworkTransient(_))));
    assert_eq!(calls.load(Ordering::SeqCst), policy.max_attempts);
}

#[tokio::test(start_paused = true)]
async fn retry_fatal_after_one_retry_tries_twice_then_fails() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(CrabError::CorruptObject {
                path: "repo/objects/x".into(),
                reason: "hash mismatch".into(),
            })
        }
    })
    .await;

    assert!(matches!(result, Err(CrabError::CorruptObject { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn retry_io_non_retryable_errno_surfaces_immediately() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls2 = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls2);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(CrabError::Io(std::io::Error::from(
                ErrorKind::PermissionDenied,
            )))
        }
    })
    .await;

    assert!(matches!(result, Err(CrabError::Io(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn backoff_delay_respects_cap() {
    let policy = RetryPolicy {
        max_attempts: 20,
        base: Duration::from_millis(100),
        cap: Duration::from_secs(10),
    };
    for attempt in 0..20 {
        let d = backoff_delay(&policy, attempt);
        assert!(
            d <= policy.cap,
            "attempt {attempt}: {d:?} exceeds cap {:?}",
            policy.cap
        );
    }
}
