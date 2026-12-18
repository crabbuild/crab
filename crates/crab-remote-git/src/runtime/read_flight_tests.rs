use super::*;
use std::time::Duration;
use tokio::sync::Notify;

#[tokio::test]
async fn last_waiter_retains_failure_reported_during_cancellation() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let flights = ReadFlights::<u8, ()>::new(crate::CacheAccess::ObjectRead);
    let cancellation = CancellationToken::new();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let admission = Arc::new(Semaphore::new(1));
    let started = Arc::new(Notify::new());
    let producer_started = started.clone();
    let mut read = Box::pin(flights.run(
        &runtime,
        0,
        &cancellation,
        &budget,
        &admission,
        move |cancellation, _| async move {
            producer_started.notify_one();
            cancellation.cancelled().await;
            Err(Error::Corrupt {
                stage: crate::CorruptionStage::PackEntry,
            })
        },
    ));
    tokio::select! {
        () = started.notified() => {},
        result = &mut read => panic!("producer ended before cancellation: {result:?}"),
    }
    cancellation.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), read).await;
    runtime.shutdown().await;
    assert!(matches!(
        result,
        Ok(Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry
        }))
    ));
}

#[tokio::test]
async fn last_waiter_stops_pending_producer() {
    for cancel in [false, true] {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let flights = ReadFlights::<u8, ()>::new(crate::CacheAccess::ObjectRead);
        let cancellation = CancellationToken::new();
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let admission = Arc::new(Semaphore::new(1));
        let started = Arc::new(Notify::new());
        let stopped = Arc::new(Notify::new());
        {
            let started = started.clone();
            let stopped = stopped.clone();
            let producer_started = started.clone();
            let mut read = Box::pin(flights.run(
                &runtime,
                0,
                &cancellation,
                &budget,
                &admission,
                move |cancellation, _| async move {
                    producer_started.notify_one();
                    cancellation.cancelled().await;
                    stopped.notify_one();
                    Err(Error::Cancelled)
                },
            ));
            tokio::select! {
                () = started.notified() => {},
                result = &mut read => panic!("producer ended before cancellation: {result:?}"),
            }
            if cancel {
                cancellation.cancel();
                assert!(matches!(
                    tokio::time::timeout(Duration::from_secs(1), read).await,
                    Ok(Err(Error::Cancelled))
                ));
            }
        }
        let stopped_before_shutdown =
            tokio::time::timeout(Duration::from_secs(1), stopped.notified()).await;
        let fresh_cancellation = CancellationToken::new();
        let fresh = tokio::time::timeout(
            Duration::from_secs(1),
            flights.run(
                &runtime,
                0,
                &fresh_cancellation,
                &budget,
                &admission,
                |cancellation, _| async move {
                    if cancellation.is_cancelled() {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
            ),
        )
        .await;
        runtime.shutdown().await;
        assert!(stopped_before_shutdown.is_ok(), "cancel={cancel}");
        assert!(
            matches!(fresh, Ok(Ok(()))),
            "fresh reader after cancel={cancel}"
        );
    }
}
