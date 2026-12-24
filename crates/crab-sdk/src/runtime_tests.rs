use std::sync::Arc;
use tokio::sync::Notify;

use super::*;

#[cfg(feature = "publish")]
#[tokio::test]
async fn mutation_deadline_retains_commit_evidence_after_cleanup() {
    let operations = Operations::default();
    let token = crate::RecoveryToken::new(
        [1; 32],
        &crate::RepositoryLocator::new("repository").unwrap(),
        crate::RefBatch::new(vec![
            crate::RefUpdate::create(
                "refs/tags/v1",
                crate::ObjectId::from_hex(&"a".repeat(40)).unwrap(),
            )
            .unwrap(),
        ])
        .unwrap(),
        None,
        None,
        &std::collections::BTreeMap::new(),
        None,
    )
    .unwrap();
    let started = Arc::new(Notify::new());
    let worker_started = started.clone();
    let options = OperationOptions::default()
        .with_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    let mut request = Box::pin(operations.run_mutation(options, |cancel| async move {
        worker_started.notify_one();
        cancel.cancelled().await;
        Ok(crate::MutationOutcome::Committed {
            receipt: crate::CommitReceipt {
                recovery: token,
                transaction_id: "b".repeat(64),
            },
            readiness: crate::Readiness::Pending,
        })
    }));
    tokio::select! {
        result = &mut request => panic!("worker unexpectedly returned: {result:?}"),
        started = tokio::time::timeout(std::time::Duration::from_secs(2), started.notified()) => started.unwrap(),
    }
    // Advance only after admission; scheduler delay must not turn this
    // in-flight deadline check into an admission rejection.
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let result = request.await.unwrap();
    assert!(matches!(
        result,
        crate::MutationOutcome::Committed {
            readiness: crate::Readiness::Pending,
            ..
        }
    ));
    close(&operations).await.unwrap();
}

async fn close(operations: &Operations) -> Result<()> {
    operations.drain().await;
    operations.take_failure()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_request_cancels_worker_and_close_waits_for_cleanup() {
    let operations = Operations::default();
    let started = Arc::new(Notify::new());
    let cancelled = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let worker_started = started.clone();
    let worker_cancelled = cancelled.clone();
    let worker_release = release.clone();
    let mut request = Box::pin(operations.run(
        OperationOptions::default(),
        move |cancel| async move {
            worker_started.notify_one();
            cancel.cancelled().await;
            worker_cancelled.notify_one();
            worker_release.notified().await;
            Ok(())
        },
    ));
    tokio::select! {
        result = &mut request => panic!("worker unexpectedly returned: {result:?}"),
        () = started.notified() => {}
    }
    drop(request);
    tokio::time::timeout(std::time::Duration::from_secs(2), cancelled.notified())
        .await
        .unwrap();
    let mut close = Box::pin(close(&operations));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut close)
            .await
            .is_err()
    );
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(2), close)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        operations
            .run(OperationOptions::default(), |_| async { Ok(()) })
            .await
            .unwrap_err()
            .kind(),
        ErrorKind::Cancelled
    );
}

#[tokio::test]
async fn close_reports_cleanup_failure_on_either_side_of_result_delivery() {
    for drop_before_send in [true, false] {
        let operations = Operations::default();
        let release = Arc::new(Notify::new());
        let worker_release = release.clone();
        let started = Arc::new(Notify::new());
        let worker_started = started.clone();
        let task = operations
            .start(OperationOptions::default(), move |_| async move {
                worker_started.notify_one();
                worker_release.notified().await;
                Err::<(), _>(Error::new(ErrorKind::Cancelled, "cancelled").with_cleanup(
                    Error::with_source(
                        ErrorKind::Io,
                        "cleanup failed",
                        std::io::Error::from(std::io::ErrorKind::PermissionDenied),
                    ),
                ))
            })
            .unwrap();
        started.notified().await;
        if drop_before_send {
            drop(task);
            release.notify_one();
        } else {
            release.notify_one();
            operations.tasks.close();
            operations.tasks.wait().await;
            drop(task);
        }
        let error = close(&operations).await.unwrap_err();
        let cleanup = error.cleanup_error().unwrap();
        let source = std::error::Error::source(cleanup)
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .unwrap();
        assert_eq!(
            (error.kind(), cleanup.kind(), source.kind()),
            (
                ErrorKind::Cancelled,
                ErrorKind::Io,
                std::io::ErrorKind::PermissionDenied
            ),
        );
        close(&operations).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn caller_cancellation_and_deadline_wait_for_worker_cleanup() {
    for deadline in [false, true] {
        let operations = Operations::default();
        let caller = crate::Cancellation::default();
        let (progress, mut receiver) = crate::Progress::channel();
        let mut options = OperationOptions::default()
            .with_cancellation(caller.clone())
            .with_progress(progress);
        if deadline {
            options = options
                .with_deadline(std::time::Instant::now() + std::time::Duration::from_secs(1));
        }
        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let worker_started = started.clone();
        let worker_cancelled = cancelled.clone();
        let worker_release = release.clone();
        let mut task = operations
            .start(options, move |cancel| async move {
                worker_started.notify_one();
                cancel.cancelled().await;
                worker_cancelled.notify_one();
                worker_release.notified().await;
                Err::<(), _>(
                    Error::new(ErrorKind::Cancelled, "cancelled")
                        .with_cleanup(Error::new(ErrorKind::Io, "cleanup failed")),
                )
            })
            .unwrap();
        started.notified().await;
        assert_eq!(
            receiver.next().await,
            Some(crate::ProgressEvent {
                operation_id: task.id(),
                update: crate::ProgressUpdate::Started
            })
        );
        if !deadline {
            caller.cancel();
        }
        tokio::time::timeout(std::time::Duration::from_secs(3), cancelled.notified())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), task.wait())
                .await
                .is_err()
        );
        assert_eq!(
            receiver.next().await,
            Some(crate::ProgressEvent {
                operation_id: task.id(),
                update: crate::ProgressUpdate::Cancelling
            })
        );
        release.notify_one();
        let error = task.wait().await.unwrap_err();
        assert_eq!(
            (error.kind(), error.cleanup_error().unwrap().kind()),
            (
                if deadline {
                    ErrorKind::Timeout
                } else {
                    ErrorKind::Cancelled
                },
                ErrorKind::Io
            ),
        );
        close(&operations).await.unwrap();
    }
}

#[tokio::test]
async fn dropping_one_operation_does_not_cancel_shared_caller_scope() {
    let operations = Operations::default();
    let caller = crate::Cancellation::default();
    let options = OperationOptions::default().with_cancellation(caller.clone());
    let task = operations
        .start(options.clone(), |cancel| async move {
            cancel.cancelled().await;
            Err::<(), _>(Error::new(ErrorKind::Cancelled, "cancelled"))
        })
        .unwrap();
    drop(task);
    let result = operations.run(options, |_| async { Ok(42) }).await.unwrap();
    assert_eq!((caller.is_cancelled(), result), (false, 42));
    close(&operations).await.unwrap();
}

#[tokio::test]
async fn operation_identity_survives_unobserved_cleanup_and_is_unique() {
    let operations = Operations::default();
    let first = operations
        .start(OperationOptions::default(), |_| async {
            Err::<(), _>(
                Error::new(ErrorKind::Io, "failed")
                    .with_cleanup(Error::new(ErrorKind::Transport, "cleanup failed")),
            )
        })
        .unwrap();
    let id = first.id();
    operations.tasks.close();
    operations.tasks.wait().await;
    drop(first);
    let error = close(&operations).await.unwrap_err();
    assert_eq!(
        (
            error.operation_id(),
            error.cleanup_error().unwrap().operation_id()
        ),
        (Some(id), Some(id))
    );
    let rejected = operations
        .start(OperationOptions::default(), |_| async { Ok(()) })
        .err()
        .unwrap();
    assert!(rejected.operation_id().is_some_and(|next| next != id));
}

#[tokio::test]
async fn ordinary_abandoned_cancellation_is_not_a_close_failure() {
    let operations = Operations::default();
    let task = operations
        .start(OperationOptions::default(), |cancel| async move {
            cancel.cancelled().await;
            Err::<(), _>(Error::new(ErrorKind::Cancelled, "cancelled"))
        })
        .unwrap();
    drop(task);
    close(&operations).await.unwrap();
}

#[tokio::test]
async fn close_retains_only_first_unobserved_failure() {
    let operations = Operations::default();
    for kind in [ErrorKind::Corruption, ErrorKind::Transport] {
        let task = operations
            .start(OperationOptions::default(), move |_| async move {
                Err::<(), _>(Error::new(kind, "worker failed"))
            })
            .unwrap();
        operations.tasks.close();
        operations.tasks.wait().await;
        drop(task);
    }
    assert_eq!(
        close(&operations).await.unwrap_err().kind(),
        ErrorKind::Corruption
    );
}

#[tokio::test]
async fn worker_result_preserves_typed_error() {
    let operations = Operations::default();
    let (progress, receiver) = crate::Progress::channel();
    drop(receiver);
    let result: Result<()> = operations
        .run(
            OperationOptions::default().with_progress(progress),
            |_| async { Err(Error::new(ErrorKind::Conflict, "expected conflict")) },
        )
        .await;
    close(&operations).await.unwrap();
    assert_eq!(result.unwrap_err().kind(), ErrorKind::Conflict);
}
