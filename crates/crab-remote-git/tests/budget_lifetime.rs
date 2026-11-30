use std::sync::Arc;

use crab_remote_git::{OperationLimits, RemoteGitRuntime};

#[test]
fn admission_does_not_keep_runtime_caches_alive() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let weak = Arc::downgrade(&runtime);
    let admission = runtime
        .read_admission(OperationLimits::default(), Default::default())
        .unwrap();
    drop(runtime);
    assert!(weak.upgrade().is_none());
    drop(admission);
}

#[tokio::test]
async fn admission_records_budget_metrics_after_runtime_drop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crab_remote_git::{MetricKind, MetricObservation, RemoteGitMetrics};

    struct BudgetEvents(AtomicUsize);

    impl RemoteGitMetrics for BudgetEvents {
        fn record(&self, observation: MetricObservation) {
            if observation.kind == MetricKind::Budget {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let metrics = Arc::new(BudgetEvents(AtomicUsize::new(0)));
    let runtime = Arc::new(RemoteGitRuntime::new(Default::default(), metrics.clone()).unwrap());
    let admission = runtime
        .read_admission(
            OperationLimits {
                max_storage_requests: 1,
                ..Default::default()
            },
            Default::default(),
        )
        .unwrap();
    drop(runtime);
    admission.request().await.unwrap();
    let _ = admission.request().await;
    assert_eq!(metrics.0.load(Ordering::Relaxed), 1);
}
