use super::*;

#[test]
fn peer_deadline_counts_all_files_in_a_scan_assignment() {
    let file = serde_json::json!({
        "path": "data",
        "size": crate::iceberg::scan_plan::MAX_TRANSFER,
        "rows": 1
    });
    let small = serde_json::from_value(serde_json::json!([file])).unwrap();
    let large = serde_json::from_value(serde_json::json!([file, file])).unwrap();
    assert_eq!(remote_time(Some(&small), false), REMOTE_TIME);
    assert_eq!(remote_time(Some(&large), false), Duration::from_secs(35));
    assert_eq!(remote_time(Some(&large), true), remote_time(None, true));
}

#[cfg(unix)]
pub(in crate::iceberg) async fn interrupt_after_one_partition(
    server: &Arc<Server>,
    repo: Uuid,
    request: serde_json::Value,
) {
    let repo = server.repositories.by_id(repo).unwrap();
    let actor = crate::auth::Identity {
        issuer: server.auth.as_ref().unwrap().issuer().to_owned(),
        subject: "alice-id".into(),
        name: "Alice".into(),
    };
    let lease = Attempt {
        request: serde_json::from_value(request["request_id"].clone()).unwrap(),
        lease: Uuid::now_v7(),
    };
    let request: query::Request = serde_json::from_value(request).unwrap();
    let digest = blake3::hash(
        &crate::iceberg::tree::canonical(&(
            repo.ownership_epoch,
            repo.identity.placement_generation(),
            &actor.issuer,
            &actor.subject,
            &request,
        ))
        .unwrap(),
    )
    .to_hex()
    .to_string();
    let catalog = Catalog {
        server: server.clone(),
        repository: repo.clone(),
        principal: crate::auth::Principal::table_query(repo.id, actor.clone()),
        reference: "refs/heads/dev".into(),
    };
    let reader = Pinned::open(&catalog).await.unwrap();
    let commit = reader.commit();
    query::change(
        server,
        &repo,
        lease,
        Action::Claim {
            digest,
            commit: Some(commit.clone()),
        },
    )
    .await
    .unwrap();
    let prepared = Prepared::open(&catalog, &reader, &request)
        .await
        .ok()
        .unwrap();
    let job = Job {
        paged: false,
        background: false,
        actor,
        request: serde_json::to_string(&request).unwrap(),
        commit,
        ownership: repo.ownership_epoch,
        placement: repo.identity.placement_generation(),
        pages: Vec::new(),
        fingerprint: prepared.fingerprint().unwrap(),
        partitions: 3,
        exchange: None,
    };
    query::change(server, &repo, lease, Action::Start(job.clone()))
        .await
        .unwrap();
    run_scan(
        &catalog,
        prepared,
        &job,
        Task {
            background: false,
            repo: repo.id,
            lease,
            slot: 0,
        },
    )
    .await
    .unwrap();
    reader.finish(Ok(())).await.unwrap();
    // No release. The next host must take over using the Cell's clock.
}

#[tokio::test]
async fn overlapping_schedulers_share_only_the_current_observation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Counter(AtomicUsize);
    #[async_trait::async_trait]
    impl Inventory for Counter {
        async fn peers(&self, _: &str) -> Vec<NodeView> {
            self.0.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Vec::new()
        }
    }
    let counter = Arc::new(Counter::default());
    let fleet = Fleet::new(
        counter.clone(),
        OwnerNode {
            name: "owner".into(),
            advertise: String::new(),
            generation: "one".into(),
        },
        reqwest::Client::new(),
    );
    tokio::join!(fleet.peers(), fleet.peers(), fleet.peers());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    fleet.peers().await;
    assert_eq!(counter.0.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn shrinking_fleet_reuses_only_successful_peers_for_pending_slots() {
    let calls = std::cell::RefCell::new(Vec::new());
    let replies = super::assign_pending(&[1, 3, 4, 6], 2, |slot, peer| {
        calls.borrow_mut().push((slot, peer));
        std::future::ready(if peer == 0 {
            Dispatch::Unknown
        } else {
            Dispatch::Accepted
        })
    })
    .await;
    assert_eq!(calls.into_inner(), [(1, 0), (3, 1), (4, 1), (6, 1)]);
    assert_eq!(replies, [false, true, true, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fast_peer_takes_another_slot_while_a_straggler_is_running() {
    let done = tokio::sync::Notify::new();
    let replies = super::assign_pending(&[1, 2, 3], 2, |slot, peer| {
        let done = &done;
        async move {
            if slot == 1 {
                done.notified().await;
                return Dispatch::Unknown;
            }
            assert_eq!(peer, 1);
            if slot == 3 {
                done.notify_one();
            }
            Dispatch::Accepted
        }
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), replies)
            .await
            .unwrap(),
        [false, true, true]
    );
}

#[tokio::test]
async fn peer_failures_leave_unassigned_slots_for_checkpoint_reconciliation() {
    let replies =
        super::assign_pending(&[1, 2, 3], 1, |_, _| std::future::ready(Dispatch::Unknown)).await;
    assert_eq!(replies, [false]);
}

#[tokio::test]
async fn refusal_moves_only_unstarted_work_to_an_idle_peer() {
    let calls = std::cell::RefCell::new(Vec::new());
    let replies = assign_pending(&[1, 3, 4], 3, |slot, peer| {
        calls.borrow_mut().push((slot, peer));
        async move {
            match peer {
                0 => {
                    tokio::task::yield_now().await;
                    Dispatch::Declined
                }
                1 => Dispatch::Unknown,
                _ => Dispatch::Accepted,
            }
        }
    })
    .await;
    assert_eq!(calls.into_inner(), [(1, 0), (3, 1), (4, 2), (1, 2)]);
    assert_eq!(replies, [true, false, true]);
}

#[tokio::test]
async fn repeated_refusals_stop_after_one_reassignment() {
    let calls = std::cell::RefCell::new(Vec::new());
    let replies = assign_pending(&[7], 4, |slot, peer| {
        calls.borrow_mut().push((slot, peer));
        std::future::ready(Dispatch::Declined)
    })
    .await;
    assert_eq!(calls.into_inner(), [(7, 0), (7, 1)]);
    assert_eq!(replies, [false]);
}

#[test]
fn only_fresh_attempts_retry_distributed_worker_limits_locally() {
    for (failure, retry) in [
        (WorkerFailure::SpillLimit, true),
        (WorkerFailure::ResourceLimit, true),
        (WorkerFailure::ResultLimit, true),
        (WorkerFailure::UnsupportedSql, false),
        (WorkerFailure::ExecutionFailed, false),
    ] {
        let error = CatalogError::Worker(failure);
        assert_eq!(retry_locally(&error, false), retry, "{failure:?}");
        assert!(!retry_locally(&error, true), "{failure:?}");
    }
}
