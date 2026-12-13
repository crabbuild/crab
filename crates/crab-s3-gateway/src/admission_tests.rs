use super::*;

fn admission(wait_timeout: Duration) -> Admission {
    Admission::with_timeout(
        8,
        CancellationToken::new(),
        wait_timeout,
        Metrics::new().unwrap(),
    )
}

#[test]
fn request_budget_is_partitioned_without_expansion() {
    let admission = admission(Duration::from_secs(1));

    assert_eq!(admission.control.active.available_permits(), 2);
    assert_eq!(admission.read.active.available_permits(), 4);
    assert_eq!(admission.transfer.active.available_permits(), 2);
}

#[tokio::test]
async fn saturated_transfers_do_not_consume_control_or_read_capacity() {
    let admission = admission(Duration::from_secs(1));
    let _first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();

    let _control = admission.acquire(RequestClass::Control).await.unwrap();
    let _read = admission.acquire(RequestClass::Read).await.unwrap();
}

#[tokio::test]
async fn queued_request_acquires_released_capacity() {
    let admission = admission(Duration::from_secs(1));
    let first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();
    let queued_admission = admission.clone();
    let queued =
        tokio::spawn(async move { queued_admission.acquire(RequestClass::Transfer).await });
    tokio::task::yield_now().await;

    drop(first);

    queued.await.unwrap().unwrap();
}

#[tokio::test]
async fn queue_bound_rejects_excess_work() {
    let admission = admission(Duration::from_secs(1));
    let _first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();
    let mut queued = Vec::new();
    for _ in 0..8 {
        let queued_admission = admission.clone();
        queued.push(tokio::spawn(async move {
            queued_admission.acquire(RequestClass::Transfer).await
        }));
    }
    while admission.transfer.queued.available_permits() != 0 {
        tokio::task::yield_now().await;
    }

    assert_eq!(
        admission.acquire(RequestClass::Transfer).await.unwrap_err(),
        Error::Overloaded
    );
    admission.cancellation.cancel();
    for task in queued {
        assert_eq!(task.await.unwrap().unwrap_err(), Error::Cancelled);
    }
}

#[tokio::test]
async fn wait_timeout_releases_queue_capacity() {
    let admission = admission(Duration::from_millis(1));
    let _first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();

    assert_eq!(
        admission.acquire(RequestClass::Transfer).await.unwrap_err(),
        Error::AdmissionTimeout
    );
    assert_eq!(admission.transfer.queued.available_permits(), 8);
}

#[tokio::test]
async fn cancellation_releases_queue_capacity() {
    let admission = admission(Duration::from_secs(1));
    let _first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();
    let queued_admission = admission.clone();
    let queued =
        tokio::spawn(async move { queued_admission.acquire(RequestClass::Transfer).await });
    while admission.transfer.queued.available_permits() == 8 {
        tokio::task::yield_now().await;
    }

    admission.cancellation.cancel();

    assert_eq!(queued.await.unwrap().unwrap_err(), Error::Cancelled);
    assert_eq!(admission.transfer.queued.available_permits(), 8);
}

#[tokio::test]
async fn snapshot_reports_capacity_pressure_and_bounded_outcomes() {
    let admission = admission(Duration::from_secs(1));
    let _first = admission.acquire(RequestClass::Transfer).await.unwrap();
    let _second = admission.acquire(RequestClass::Transfer).await.unwrap();
    let queued_admission = admission.clone();
    let queued =
        tokio::spawn(async move { queued_admission.acquire(RequestClass::Transfer).await });
    while admission.transfer.queued.available_permits() == 8 {
        tokio::task::yield_now().await;
    }

    let transfer = admission.snapshot()[2];
    assert_eq!(
        (
            transfer.class.label(),
            transfer.active,
            transfer.active_capacity,
            transfer.queued,
            transfer.queue_capacity,
        ),
        ("transfer", 2, 2, 1, 8)
    );

    admission.cancellation.cancel();
    assert_eq!(queued.await.unwrap().unwrap_err(), Error::Cancelled);
    assert!(admission.metrics.render(&admission).contains(
        "crab_s3_gateway_admission_events_total{class=\"transfer\",outcome=\"cancelled\"} 1"
    ));
}
