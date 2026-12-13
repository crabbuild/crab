use super::*;

#[tokio::test]
async fn derived_graph_reads_share_capture_admission_without_tightening_later_reads() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let limits = OperationLimits {
        max_storage_requests: 1,
        ..OperationLimits::default()
    };
    let capture =
        OperationBudget::new(limits, runtime.clone()).read_admission(CancellationToken::new());
    capture.request().await.unwrap();
    let opening = OperationBudget::new(limits, runtime.clone())
        .with_parent_read_admission(capture)
        .read_admission(CancellationToken::new());
    let exhausted = opening.request().await.is_err();
    let later = OperationBudget::new(limits, runtime)
        .read_admission(CancellationToken::new())
        .request()
        .await
        .is_ok();
    assert!(exhausted && later);
}

#[tokio::test]
async fn read_admission_reuses_the_first_budget_rejection() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let budget = OperationBudget::new(
        OperationLimits {
            max_storage_requests: 1,
            max_fetched_bytes: 1,
            ..OperationLimits::default()
        },
        runtime,
    );
    let admission = budget.read_admission(CancellationToken::new());

    let first = admission.bytes(2).await.expect_err("byte limit");
    let second = admission.request().await.expect_err("sticky rejection");

    for rejection in [first, second] {
        assert!(matches!(
            rejection
                .downcast_ref::<RejectedRead>()
                .map(|error| error.0.as_ref()),
            Some(Error::LimitExceeded {
                limit: "fetched bytes",
                actual: 2,
                maximum: 1,
            })
        ));
    }
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        0
    );
}

#[test]
fn counter_overflow_fails_closed_without_changing_other_dimensions() {
    let limits = OperationLimits {
        max_response_bytes: u64::MAX,
        ..OperationLimits::default()
    };
    let mut budget = WorkBudget::new(limits);
    budget
        .charge(BudgetDimension::ResponseBytes, u64::MAX)
        .expect("maximum charge");
    assert!(matches!(
        budget.charge(BudgetDimension::ResponseBytes, 1),
        Err(Error::LimitExceeded {
            limit: "response bytes",
            actual: u64::MAX,
            maximum: u64::MAX,
        })
    ));
    budget
        .charge(BudgetDimension::StorageRequests, 1)
        .expect("other dimension remains usable");
}

#[test]
fn depth_tracks_maximum_observed_nesting_instead_of_total_walks() {
    let limits = OperationLimits {
        max_depth: 3,
        ..OperationLimits::default()
    };
    let mut budget = WorkBudget::new(limits);
    for depth in [1, 2, 3, 1, 3] {
        budget
            .charge(BudgetDimension::Depth, depth)
            .expect("depth within limit");
    }
    assert!(matches!(
        budget.charge(BudgetDimension::Depth, 4),
        Err(Error::LimitExceeded {
            limit: "traversal depth",
            actual: 4,
            maximum: 3,
        })
    ));
}
