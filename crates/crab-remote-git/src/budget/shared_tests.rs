use super::*;
use crate::{OperationLimits, RemoteGitRuntime};

#[tokio::test]
async fn coalesced_origin_receipts_have_one_live_owner_without_replaying_to_late_joiners() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let (first, _) = crab_storage::ReadProgress::channel();
    let (second, _) = crab_storage::ReadProgress::channel();
    let first_budget = budget(100).with_read_progress(first.clone());
    let second_budget = budget(100).with_read_progress(second.clone());
    let first_cancel = CancellationToken::new();
    let second_cancel = CancellationToken::new();
    let first_lease = shared
        .register(&first_budget, &first_cancel)
        .await
        .unwrap()
        .unwrap();
    crab_storage::ReadAdmission::received(shared.as_ref(), 5).await;
    let second_lease = shared
        .register(&second_budget, &second_cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((first.received_bytes(), second.received_bytes()), (5, 0));
    first_cancel.cancel();
    crab_storage::ReadAdmission::received(shared.as_ref(), 7).await;
    assert_eq!((first.received_bytes(), second.received_bytes()), (5, 7));
    drop((first_lease, second_lease));
}

fn budget(maximum: u64) -> OperationBudget {
    OperationBudget::new(
        OperationLimits {
            max_inflated_bytes: maximum,
            ..OperationLimits::default()
        },
        Arc::new(RemoteGitRuntime::default()),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn departed_ledgers_are_bounded_without_double_charging_rejoins() {
    let shared = SharedBudget::new(CancellationToken::new(), 2);
    let cancellation = CancellationToken::new();
    let first = budget(100);
    let first_registration = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    shared
        .charge(BudgetDimension::InflatedBytes, 2)
        .await
        .unwrap();
    let survivor = budget(100);
    let _survivor = shared
        .register(&survivor, &cancellation)
        .await
        .unwrap()
        .unwrap();
    drop(first_registration);
    shared
        .charge(BudgetDimension::InflatedBytes, 3)
        .await
        .unwrap();
    assert!(matches!(
        shared.register(&budget(100), &cancellation).await,
        Err(Error::LimitExceeded {
            limit: "shared read participants",
            maximum: 2,
            ..
        })
    ));
    let _rejoined = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first.usage().await.amount(BudgetDimension::InflatedBytes),
        5
    );
    assert!(!shared.cancellation.is_cancelled());
}

#[tokio::test(flavor = "multi_thread")]
async fn late_waiters_replay_every_work_dimension_and_depth_is_a_maximum() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let first = budget(100);
    let _first = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    for dimension in BudgetDimension::ALL {
        shared.charge(dimension, 4).await.unwrap();
    }
    shared.charge(BudgetDimension::Depth, 2).await.unwrap();
    let late = budget(100);
    let late_registration = shared
        .register(&late, &cancellation)
        .await
        .unwrap()
        .unwrap();
    for dimension in BudgetDimension::ALL {
        assert_eq!(late.usage().await.amount(dimension), 4, "{dimension:?}");
    }
    drop(late_registration);
    shared
        .charge(BudgetDimension::HistoryCommits, 1)
        .await
        .unwrap();
    let _rejoined = shared
        .register(&late, &cancellation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        late.usage().await.amount(BudgetDimension::HistoryCommits),
        5
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_producer_follows_live_budgets_without_a_default_semantic_ceiling() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let tight = OperationBudget::new(
        OperationLimits {
            max_history_commits: 1,
            ..Default::default()
        },
        runtime.clone(),
    );
    let (rejected, _tight) = shared
        .register(&tight, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let producer = OperationBudget::shared(shared.clone(), runtime.clone());
    producer
        .charge(BudgetDimension::HistoryCommits, 1)
        .await
        .unwrap();
    let generous = OperationBudget::new(
        OperationLimits {
            max_history_commits: 20_000,
            ..Default::default()
        },
        runtime,
    );
    let _generous = shared
        .register(&generous, &cancellation)
        .await
        .unwrap()
        .unwrap();
    producer
        .charge(BudgetDimension::HistoryCommits, 15_000)
        .await
        .unwrap();
    assert!(matches!(
        rejected.borrow().as_deref(),
        Some(Error::LimitExceeded { maximum: 1, .. })
    ));
    assert_eq!(
        generous
            .usage()
            .await
            .amount(BudgetDimension::HistoryCommits),
        15_001
    );
    assert_eq!(
        producer.remaining(BudgetDimension::HistoryCommits).await,
        4_999
    );
    assert_eq!(
        producer
            .usage()
            .await
            .amount(BudgetDimension::HistoryCommits),
        15_001
    );
}

#[tokio::test]
async fn rejecting_one_participant_does_not_reject_other_budgets() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let tight = budget(1);
    let generous = budget(10);
    let (tight_result, _tight_lease) = shared
        .register(&tight, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let (generous_result, _generous_lease) = shared
        .register(&generous, &cancellation)
        .await
        .unwrap()
        .unwrap();
    shared
        .charge(BudgetDimension::InflatedBytes, 2)
        .await
        .unwrap();
    assert!(matches!(
        tight_result.borrow().as_deref(),
        Some(Error::LimitExceeded { maximum: 1, .. })
    ));
    assert!(generous_result.borrow().is_none());
    assert_eq!(
        generous
            .usage()
            .await
            .amount(BudgetDimension::InflatedBytes),
        2
    );
}

fn versions_ahead(operation: &OperationBudget, maximum: u64) -> OperationBudget {
    operation.for_versions_ahead(OperationLimits {
        max_inflated_bytes: maximum,
        ..OperationLimits::default()
    })
}

#[tokio::test]
async fn refused_versions_ahead_leave_the_callers_of_their_operation_alone() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let (rejection, _lease) = shared
        .register(&budget(100), &CancellationToken::new())
        .await
        .unwrap()
        .unwrap();
    let operation = OperationBudget::shared(shared, Arc::new(RemoteGitRuntime::default()));
    let ahead = versions_ahead(&operation, 25);
    let refused = ahead.charge(BudgetDimension::InflatedBytes, 26).await;
    let rest = operation.charge(BudgetDimension::InflatedBytes, 100).await;
    assert!(refused.is_err() && rest.is_ok() && rejection.borrow().is_none());
}

#[tokio::test]
async fn a_read_that_refused_versions_ahead_still_admits_their_operation() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let operation = budget(100);
    let ahead = versions_ahead(&operation, 1);
    let mut leases = Vec::new();
    // The other caller keeps the read going.
    for budget in [&ahead, &budget(100)] {
        leases.push(shared.register(budget, &cancellation).await.unwrap());
    }
    shared
        .charge(BudgetDimension::InflatedBytes, 2)
        .await
        .unwrap();
    leases.push(shared.register(&operation, &cancellation).await.unwrap());
    let refused = leases.iter().flatten();
    let refused = refused.map(|(rejection, _)| rejection.borrow().is_some());
    assert_eq!(refused.collect::<Vec<_>>(), [true, false, false]);
}

#[tokio::test]
async fn versions_ahead_go_by_the_caller_that_has_the_least_left() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let mut leases = Vec::new();
    for maximum in [10, 100] {
        let budget = budget(maximum);
        leases.push(shared.register(&budget, &cancellation).await.unwrap());
    }
    let dimension = BudgetDimension::InflatedBytes;
    let left = shared.remaining(dimension).await;
    let left_for_all = shared.remaining_for_all(dimension).await;
    assert_eq!((left, left_for_all), (100, 10));
}

#[tokio::test]
async fn late_participants_reserve_prior_work_once_per_operation() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let first = budget(10);
    let _first = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    shared
        .charge(BudgetDimension::InflatedBytes, 2)
        .await
        .unwrap();
    let late = budget(10);
    let _late = shared
        .register(&late, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let _same_operation = shared
        .register(&late, &cancellation)
        .await
        .unwrap()
        .unwrap();
    shared
        .charge(BudgetDimension::InflatedBytes, 1)
        .await
        .unwrap();
    assert_eq!(late.usage().await.amount(BudgetDimension::InflatedBytes), 3);
    let tight = budget(1);
    let (rejected, _rejected_lease) = shared
        .register(&tight, &cancellation)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        rejected.borrow().as_deref(),
        Some(Error::LimitExceeded { maximum: 1, .. })
    ));
}

#[tokio::test]
async fn released_participants_stop_charging_without_cancelling_survivors() {
    let parent = CancellationToken::new();
    let shared = SharedBudget::new(parent.clone(), 256);
    let cancellation = CancellationToken::new();
    let first = budget(10);
    let survivor = budget(10);
    let first_registration = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let survivor_registration = shared
        .register(&survivor, &cancellation)
        .await
        .unwrap()
        .unwrap();
    drop(first_registration);
    shared
        .charge(BudgetDimension::InflatedBytes, 2)
        .await
        .unwrap();
    assert_eq!(
        first.usage().await.amount(BudgetDimension::InflatedBytes),
        0
    );
    assert_eq!(
        survivor
            .usage()
            .await
            .amount(BudgetDimension::InflatedBytes),
        2
    );
    assert!(!shared.cancellation.is_cancelled());
    let rejoined = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first.usage().await.amount(BudgetDimension::InflatedBytes),
        2
    );
    drop(rejoined);
    drop(survivor_registration);
    assert!(shared.cancellation.is_cancelled());
    assert!(!parent.is_cancelled());
    assert!(
        shared
            .register(&budget(10), &cancellation)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn interrupted_admission_preserves_rejoin_accounting() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let first = budget(10);
    let second = budget(10);
    let _first = shared
        .register(&first, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let _second = shared
        .register(&second, &cancellation)
        .await
        .unwrap()
        .unwrap();
    let (charged, blocked) = {
        let state = shared.state.lock().await;
        let mut participants = state.participants.values();
        (
            participants.next().unwrap().budget.clone(),
            participants.next().unwrap().budget.clone(),
        )
    };
    let super::super::BudgetOwner::Operation(work) = &blocked.owner else {
        panic!("ordinary participant budget");
    };
    let held = work.lock().await;
    let mut admission = Box::pin(shared.charge(BudgetDimension::InflatedBytes, 2));
    tokio::select! {
        result = &mut admission => panic!("admission passed blocked participant: {result:?}"),
        () = async {
            while charged.usage().await.amount(BudgetDimension::InflatedBytes) != 2 {
                tokio::task::yield_now().await;
            }
        } => {},
    }
    drop(admission);
    drop(held);
    let _rejoined = shared
        .register(&charged, &cancellation)
        .await
        .unwrap()
        .unwrap();
    shared
        .charge(BudgetDimension::InflatedBytes, 1)
        .await
        .unwrap();
    assert_eq!(
        (
            charged.usage().await.amount(BudgetDimension::InflatedBytes),
            blocked.usage().await.amount(BudgetDimension::InflatedBytes)
        ),
        (3, 3)
    );
}

#[tokio::test]
async fn exhausted_producer_cannot_accept_a_fresh_participant() {
    let shared = SharedBudget::new(CancellationToken::new(), 256);
    let cancellation = CancellationToken::new();
    let tight = budget(1);
    let _tight = shared
        .register(&tight, &cancellation)
        .await
        .unwrap()
        .unwrap();
    assert!(
        shared
            .charge(BudgetDimension::InflatedBytes, 2)
            .await
            .is_err()
    );
    assert!(shared.cancellation.is_cancelled());
    assert!(
        shared
            .register(&budget(10), &cancellation)
            .await
            .unwrap()
            .is_none()
    );
}
