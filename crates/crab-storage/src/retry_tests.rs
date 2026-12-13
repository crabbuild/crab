use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

fn boxed(msg: &'static str) -> Box<dyn std::error::Error + Send + Sync + 'static> {
    Box::<dyn std::error::Error + Send + Sync>::from(msg)
}

fn transient_err() -> StorageError {
    StorageError::NetworkTransient {
        source: object_store::Error::Generic {
            store: "S3",
            source: boxed("connection reset"),
        },
    }
}

#[test]
fn classifies_network_transient_as_transient() {
    assert_eq!(retry_class(&transient_err()), RetryClass::Transient);
}

#[test]
fn classifies_throttled_and_carries_retry_after() {
    let retry_after = Some(Duration::from_millis(250));
    let err = StorageError::Throttled {
        retry_after,
        source: None,
    };

    assert_eq!(retry_class(&err), RetryClass::Throttled { retry_after });
}

#[test]
fn classifies_state_conflict_as_state_dependent() {
    let err = StorageError::StateConflict {
        path: "repo/refs/heads/main".to_owned(),
    };

    assert_eq!(retry_class(&err), RetryClass::StateDependent);
}

#[test]
fn classifies_retryable_io_as_inspect_errno() {
    let err = StorageError::Io {
        source: std::io::Error::from(ErrorKind::Interrupted),
    };

    assert_eq!(retry_class(&err), RetryClass::InspectErrno);
}

#[test]
fn classifies_non_retryable_io_as_fatal() {
    let err = StorageError::Io {
        source: std::io::Error::from(ErrorKind::PermissionDenied),
    };

    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_raw_object_store_generic_as_transient() {
    let err = StorageError::ObjectStore {
        source: object_store::Error::Generic {
            store: "S3",
            source: boxed("5xx"),
        },
    };

    assert_eq!(retry_class(&err), RetryClass::Transient);
}

#[test]
fn classifies_raw_object_store_precondition_as_state_dependent() {
    let err = StorageError::ObjectStore {
        source: object_store::Error::Precondition {
            path: "repo/refs/heads/main".into(),
            source: boxed("if-match failed"),
        },
    };

    assert_eq!(retry_class(&err), RetryClass::StateDependent);
}

#[test]
fn classifies_auth_errors_as_fatal() {
    let err = StorageError::AuthFailed {
        path: "repo/packs/abc".to_owned(),
    };

    assert_eq!(retry_class(&err), RetryClass::Fatal);
}

#[test]
fn classifies_corrupt_object_as_fatal_after_one_retry() {
    let err = StorageError::CorruptObject {
        path: ".crab/xorbs/abc".to_owned(),
        reason: "hash mismatch".to_owned(),
    };

    assert_eq!(retry_class(&err), RetryClass::FatalAfterOneRetry);
}

#[tokio::test(start_paused = true)]
async fn retry_succeeds_after_transient_errors() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls_ref = Arc::clone(&calls);

    let result: Result<u32> = retry(&policy, move || {
        let calls = Arc::clone(&calls_ref);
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
    let calls_ref = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls_ref);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(StorageError::Forbidden {
                path: "repo/private".to_owned(),
            })
        }
    })
    .await;

    assert!(matches!(result, Err(StorageError::Forbidden { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn retry_gives_corruption_one_retry() {
    let policy = RetryPolicy::DEFAULT;
    let calls = Arc::new(AtomicU32::new(0));
    let calls_ref = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls_ref);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(StorageError::CorruptObject {
                path: ".crab/xorbs/abc".to_owned(),
                reason: "hash mismatch".to_owned(),
            })
        }
    })
    .await;

    assert!(matches!(result, Err(StorageError::CorruptObject { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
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
    let calls_ref = Arc::clone(&calls);

    let start = tokio::time::Instant::now();
    let result: Result<u32> = retry(&policy, move || {
        let calls = Arc::clone(&calls_ref);
        async move {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err(StorageError::Throttled {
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
    let calls_ref = Arc::clone(&calls);

    let result: Result<()> = retry(&policy, move || {
        let calls = Arc::clone(&calls_ref);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(transient_err())
        }
    })
    .await;

    assert!(matches!(result, Err(StorageError::NetworkTransient { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), policy.max_attempts);
}

#[test]
fn backoff_delay_respects_cap() {
    let policy = RetryPolicy {
        max_attempts: 20,
        base: Duration::from_millis(100),
        cap: Duration::from_secs(10),
    };

    for attempt in 0..20 {
        let delay = backoff_delay(&policy, attempt);
        assert!(
            delay <= policy.cap,
            "attempt {attempt}: {delay:?} exceeds cap {:?}",
            policy.cap
        );
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_stops_retry_wait_without_dropping_the_attempt() {
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut calls = 0;
    let drained = std::sync::atomic::AtomicBool::new(false);
    let started = tokio::time::Instant::now();
    let result: Result<()> = retry_with_cancel(&RetryPolicy::DEFAULT, Some(&cancel), || {
        calls += 1;
        async {
            cancel.cancel();
            sleep(Duration::from_secs(1)).await;
            drained.store(true, Ordering::SeqCst);
            Err(StorageError::Throttled {
                retry_after: Some(Duration::from_secs(60)),
                source: None,
            })
        }
    })
    .await;
    assert!(matches!(result, Err(StorageError::Cancelled)));
    assert_eq!((calls, drained.load(Ordering::SeqCst)), (1, true));
    assert_eq!(started.elapsed(), Duration::from_secs(1));
}
