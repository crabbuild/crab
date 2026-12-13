use super::*;
use crate::tests::{
    auth_state::{DelayedAuth, PausedGet, PausedPut},
    git,
    http::Harness,
    xet::publish_history,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_projection_leaves_payload_capacity_available() {
    let origin = Arc::new(DelayedAuth::default());
    let h = Harness::new_with_store(false, false, Store::new(origin.clone())).await;
    h.initialize_directory().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&[("data", 0o100644, b"test")]),
        crab_metadata::capsule_protocol::PointerCatalog::new(),
    )
    .await;
    let view = repo.open_git_view().await.unwrap();
    let cancel = h.server.cancellation.child_token();
    let reuse = ProjectionReuse::default();
    let admission = &h.server.dataset_projections;
    let available = admission.available_permits();
    let (entered, wait_for_capture) = tokio::sync::oneshot::channel();
    let (release_capture, release) = tokio::sync::oneshot::channel();
    *origin.next_create_prefix.lock().unwrap() = Some(PausedPut {
        path: repo.layout.read_retention_prefix(),
        entered,
        release,
    });
    let state = view.state_digest();
    let lead = ProjectedRead::open(&h.server, &repo, &cancel, &reuse, &state, None);
    tokio::pin!(lead);
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(5)) => panic!("catalog capture did not reach the provider"),
        entered = wait_for_capture => entered.unwrap(),
        _ = &mut lead => panic!("catalog capture finished before its provider write"),
    }

    let (entered, wait_for_view) = tokio::sync::oneshot::channel();
    let (release_view, release) = tokio::sync::oneshot::channel();
    *origin.next_get.lock().unwrap() = Some(PausedGet {
        path: repo.layout.capsule_root_path(),
        entered,
        release,
    });
    let next = ProjectedRead::open(&h.server, &repo, &cancel, &reuse, &state, None);
    tokio::pin!(next);
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(5)) => panic!("the next reader did not start its origin view"),
        entered = wait_for_view => entered.unwrap(),
        _ = &mut next => panic!("the second reader bypassed the in-flight capture"),
    }
    release_view.send(()).unwrap();
    assert!(futures_util::poll!(&mut next).is_pending());
    assert_eq!(admission.available_permits(), available - 1);

    release_capture.send(()).unwrap();
    let (first, second) = tokio::try_join!(lead, next).unwrap();
    assert!(Arc::ptr_eq(&first.runtime, &second.runtime));
}

#[tokio::test(start_paused = true)]
async fn cached_projection_slots_expire_without_new_requests() {
    let server = Server::for_test(
        std::collections::BTreeMap::<(String, String), Repository>::new().into(),
        transfer_admission::TransferAdmission::new(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "projection-test".into(),
            1,
        ),
    );
    let cache = ProjectionReuse::default();
    let mut key = ProjectionKey {
        repository: Uuid::new_v4(),
        ownership_epoch: 1,
        placement: RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        state: "oldest".into(),
    };
    let oldest = Arc::downgrade(&cache.slot(&server, key.clone()).await);
    for index in 0..RETAINED_PROJECTIONS {
        tokio::time::advance(Duration::from_millis(1)).await;
        key.state = index.to_string();
        cache.slot(&server, key.clone()).await;
    }
    assert!(oldest.upgrade().is_none());
    assert_eq!(cache.cached.lock().await.len(), RETAINED_PROJECTIONS);

    tokio::time::advance(PROJECTION_REUSE_WINDOW).await;
    server.receives.close();
    server.receives.wait().await;
    assert!(cache.cached.lock().await.is_empty());
    server.shutdown_runtimes().await.unwrap();
}
