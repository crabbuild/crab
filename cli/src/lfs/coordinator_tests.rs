use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

fn request(index: u8, size: u64) -> TransferRequest {
    TransferRequest {
        oid: [index; 32],
        size,
    }
}

fn policy() -> TransferPolicy {
    TransferPolicy {
        max_concurrency: 2,
        max_retries: 0,
        max_retry_delay: 0,
        skip_download_errors: false,
        max_bandwidth: 0,
        in_flight_bytes: 2 * BYTE_PERMIT_UNIT,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn byte_backpressure_keeps_polling_admitted_transfers() {
    let coordinator = TransferCoordinator::new(
        TransferPolicy {
            max_concurrency: 4,
            ..policy()
        },
        &CancellationToken::new(),
    );
    let summary = tokio::time::timeout(
        Duration::from_secs(2),
        coordinator.execute(
            TransferDirection::Upload,
            (0..4).map(|index| request(index, 2 * BYTE_PERMIT_UNIT)),
            |_, _| async {
                tokio::task::yield_now().await;
                Ok(TransferOutcome::Transferred)
            },
        ),
    )
    .await
    .expect("byte admission must not prevent active transfers from releasing permits")
    .unwrap();
    assert_eq!((summary.transferred, summary.peak_active_objects), (4, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_releases_waiting_object_and_byte_admissions() {
    for max_concurrency in [1, 2] {
        let cancel = CancellationToken::new();
        let coordinator = TransferCoordinator::new(
            TransferPolicy {
                max_concurrency,
                ..policy()
            },
            &cancel,
        );
        let permit = coordinator
            .admit(request(0, 2 * BYTE_PERMIT_UNIT))
            .await
            .unwrap();
        let waiting = coordinator.admit(request(1, 2 * BYTE_PERMIT_UNIT));
        tokio::pin!(waiting);
        std::future::poll_fn(|cx| {
            assert!(waiting.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap();
        assert!(matches!(result, Err(CrabError::Cancelled)));
        drop(permit);
        assert_eq!(
            (
                coordinator.concurrency.available_permits(),
                coordinator.bytes.available_permits()
            ),
            (max_concurrency, 2),
        );
        assert_eq!(
            coordinator.metrics.active_objects.load(Ordering::Acquire),
            0
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_drains_active_attempts_and_never_becomes_skipped_success() {
    let cancel = CancellationToken::new();
    let coordinator = TransferCoordinator::new(
        TransferPolicy {
            skip_download_errors: true,
            ..policy()
        },
        &cancel,
    );
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let execution = coordinator.execute(
        TransferDirection::Download,
        [
            request(0, 2 * BYTE_PERMIT_UNIT),
            request(1, 2 * BYTE_PERMIT_UNIT),
        ],
        {
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            let completed = Arc::clone(&completed);
            move |_, _| {
                let started = Arc::clone(&started);
                let release = Arc::clone(&release);
                let completed = Arc::clone(&completed);
                async move {
                    started.notify_one();
                    release.notified().await;
                    completed.fetch_add(1, Ordering::AcqRel);
                    Ok(TransferOutcome::Transferred)
                }
            }
        },
    );
    tokio::pin!(execution);
    tokio::select! {
        _ = started.notified() => {}
        result = &mut execution => panic!("operation finished before release: {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("operation did not start"),
    }
    cancel.cancel();
    std::future::poll_fn(|cx| {
        assert!(execution.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(
        coordinator.metrics.active_objects.load(Ordering::Acquire),
        1
    );
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(2), execution)
        .await
        .unwrap();
    assert!(matches!(result, Err(CrabError::Cancelled)));
    assert_eq!(completed.load(Ordering::Acquire), 1);
    assert_eq!(
        coordinator.metrics.active_objects.load(Ordering::Acquire),
        0
    );
}

#[tokio::test]
async fn cancelled_empty_execution_is_not_success() {
    let coordinator = TransferCoordinator::new(policy(), &CancellationToken::new());
    coordinator.cancellation().cancel();
    let result = coordinator
        .execute(TransferDirection::Upload, [], |_, _| async {
            panic!("cancelled operation must not start")
        })
        .await;
    assert!(matches!(result, Err(CrabError::Cancelled)));
}

#[tokio::test]
async fn scheduler_bounds_active_objects_and_bytes_for_large_queue() {
    let coordinator = TransferCoordinator::new(
        TransferPolicy {
            max_concurrency: 4,
            max_retries: 1,
            max_retry_delay: 1,
            skip_download_errors: false,
            max_bandwidth: 0,
            in_flight_bytes: 8 * BYTE_PERMIT_UNIT,
        },
        &CancellationToken::new(),
    );
    let requests = (0..100_000).map(|index| request((index % 255) as u8, 2 * BYTE_PERMIT_UNIT));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let active_for_operation = Arc::clone(&active);
    let peak_for_operation = Arc::clone(&peak);
    let summary = coordinator
        .execute(TransferDirection::Upload, requests, move |_, _| {
            let active = Arc::clone(&active_for_operation);
            let peak = Arc::clone(&peak_for_operation);
            async move {
                let now = active.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(now, Ordering::AcqRel);
                tokio::task::yield_now().await;
                active.fetch_sub(1, Ordering::AcqRel);
                Ok(TransferOutcome::Transferred)
            }
        })
        .await
        .unwrap();

    assert_eq!(summary.requested, 100_000);
    assert!(peak.load(Ordering::Acquire) <= 4);
    assert!(summary.peak_active_bytes <= 8 * BYTE_PERMIT_UNIT);
}

#[tokio::test]
async fn first_error_stops_admission_and_cancels_remaining_work() {
    let cancel = CancellationToken::new();
    let sibling = cancel.child_token();
    let coordinator = TransferCoordinator::new(
        TransferPolicy {
            max_concurrency: 2,
            max_retries: 1,
            max_retry_delay: 1,
            skip_download_errors: false,
            max_bandwidth: 0,
            in_flight_bytes: 8 * BYTE_PERMIT_UNIT,
        },
        &cancel,
    );
    let admitted = Arc::new(AtomicUsize::new(0));
    let admitted_for_operation = Arc::clone(&admitted);
    let error = coordinator
        .execute(
            TransferDirection::Upload,
            (0..100).map(|index| request(index as u8, 1)),
            move |request, cancellation| {
                let admitted = Arc::clone(&admitted_for_operation);
                async move {
                    admitted.fetch_add(1, Ordering::AcqRel);
                    if request.oid[0] == 0 {
                        return Err(CrabError::Internal("synthetic transfer failure".to_owned()));
                    }
                    cancellation.cancelled().await;
                    Err(CrabError::Cancelled)
                }
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, CrabError::Internal(_)));
    assert!(admitted.load(Ordering::Acquire) <= 2);
    assert!(!cancel.is_cancelled() && !sibling.is_cancelled());
}

#[test]
fn oversized_request_uses_the_whole_byte_budget() {
    assert_eq!(byte_permits_for_request(64 * BYTE_PERMIT_UNIT, 8), 8);
    assert_eq!(byte_permits_for_request(0, 8), 1);
}
