use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;

fn object(index: usize) -> ObjectMeta {
    ObjectMeta {
        key: format!("repo/packs/{index}"),
        size: index as u64,
        last_modified: UNIX_EPOCH + Duration::from_secs(1),
        e_tag: Some(format!("etag-{index}")),
        version: None,
        storage_class: None,
        transitioned_at: None,
    }
}

#[tokio::test]
async fn plan_is_bounded_and_resumes_at_the_next_batch() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    let objects = (0..DEFAULT_BATCH_SIZE + 1).map(object).collect::<Vec<_>>();
    journal.set_root_identity("root").await.unwrap();
    journal.plan(&objects).await.unwrap();
    assert_eq!(journal.state().planned_batches, 2);
    assert_eq!(
        journal.next_batch().await.unwrap().unwrap().len(),
        DEFAULT_BATCH_SIZE
    );
    journal
        .complete_batch(&[objects[0].key.clone()], objects[0].size, None)
        .await
        .unwrap();

    let resumed = GcRunJournal::resume(store, "repo", &journal.state().run_id, "repo", "repo")
        .await
        .unwrap();
    assert_eq!(resumed.state().next_batch, 1);
    assert_eq!(resumed.next_batch().await.unwrap().unwrap().len(), 1);
}

#[tokio::test]
async fn resume_rejects_a_different_scope() {
    let store = Store::new(Arc::new(InMemory::new()));
    let journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    let result =
        GcRunJournal::resume(store, "repo", &journal.state().run_id, "bucket", "repo").await;
    assert!(matches!(result, Err(CrabError::CorruptObject { .. })));
}

#[tokio::test]
async fn resume_rejects_a_different_root_identity() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root-a").await.unwrap();
    journal.plan(&[object(1)]).await.unwrap();
    let resumed = GcRunJournal::resume(store, "repo", &journal.state().run_id, "repo", "repo")
        .await
        .unwrap();
    assert!(matches!(
        resumed.ensure_root_identity("root-b"),
        Err(CrabError::Configuration { .. })
    ));
}

#[tokio::test]
async fn candidate_plan_rejects_objects_outside_the_scope_namespace() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store,
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    let error = journal
        .append_candidates(&[ObjectMeta {
            key: "other/xorbs/not-in-repo".to_owned(),
            size: 1,
            last_modified: UNIX_EPOCH,
            e_tag: Some("etag".to_owned()),
            version: None,
            storage_class: None,
            transitioned_at: None,
        }])
        .await
        .expect_err("out-of-scope candidate must fail closed");
    assert!(matches!(error, CrabError::CorruptObject { .. }));
}

#[tokio::test]
async fn planning_resume_restarts_partial_plan_before_execution() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal.append_candidates(&[object(1)]).await.unwrap();
    let run_id = journal.state().run_id.clone();
    let partial_batch = batch_path(&journal.root, 0);

    let mut resumed = GcRunJournal::resume(store.clone(), "repo", &run_id, "repo", "repo")
        .await
        .unwrap();
    assert_eq!(resumed.state().phase, GcRunPhase::Planning);
    resumed
        .ensure_policy(Duration::from_secs(3600), false)
        .unwrap();
    resumed.reset_partial_plan().await.unwrap();
    assert_eq!(resumed.state().planned_batches, 0);
    assert!(matches!(
        store.head(&partial_batch).await,
        Err(CrabError::NotFound { .. })
    ));
    assert!(matches!(
        resumed.next_batch().await,
        Err(CrabError::Configuration { .. })
    ));

    resumed.append_candidates(&[object(2)]).await.unwrap();
    resumed.finish_plan().await.unwrap();
    assert_eq!(
        resumed.next_batch().await.unwrap().unwrap()[0].key,
        "repo/packs/2"
    );
}

#[tokio::test]
async fn an_unsealed_planning_run_can_be_resumed_for_root_replay() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.append_candidates(&[object(1)]).await.unwrap();
    let run_id = journal.state().run_id.clone();

    let resumed = GcRunJournal::resume(store, "repo", &run_id, "repo", "repo")
        .await
        .expect("planning runs may replay roots before sealing identity");
    assert_eq!(resumed.state().phase, GcRunPhase::Planning);
    assert!(resumed.state().root_identity.is_empty());
}

#[tokio::test]
async fn resume_rejects_a_changed_policy() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal.plan(&[object(1)]).await.unwrap();
    let resumed = GcRunJournal::resume(store, "repo", &journal.state().run_id, "repo", "repo")
        .await
        .unwrap();
    assert!(matches!(
        resumed.ensure_policy(Duration::from_secs(7200), false),
        Err(CrabError::Configuration { .. })
    ));
}

#[tokio::test]
async fn file_index_completion_marker_survives_resume() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        ".crab",
        "bucket",
        ".crab",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal
        .append_candidates(&[ObjectMeta {
            key: ".crab/xorbs/aa/hash".to_owned(),
            size: 1,
            last_modified: UNIX_EPOCH,
            e_tag: Some("etag".to_owned()),
            version: None,
            storage_class: None,
            transitioned_at: None,
        }])
        .await
        .unwrap();
    journal.finish_plan().await.unwrap();
    journal.mark_file_index_complete().await.unwrap();

    let resumed = GcRunJournal::resume(store, ".crab", &journal.state().run_id, "bucket", ".crab")
        .await
        .unwrap();
    assert!(resumed.file_index_complete());
}

#[tokio::test]
async fn completed_run_retires_batches_outcomes_and_marks() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal.plan(&[object(1)]).await.unwrap();
    let batch = batch_path(&journal.root, 0);
    let outcome = outcome_path(&journal.root, 0);
    let mark = Path::from(format!("{}/marks/live/0000/mark.json", journal.root));
    store.put(&mark, Bytes::from_static(b"mark")).await.unwrap();
    journal
        .complete_batch(&["repo/packs/1".to_owned()], 1, None)
        .await
        .unwrap();

    let state = state_path(&journal.root);
    journal.complete().await.unwrap();

    for path in [batch, outcome, mark] {
        assert!(matches!(
            store.head(&path).await,
            Err(CrabError::NotFound { .. })
        ));
    }
    let (body, _) = store.get_with_etag(&state).await.unwrap();
    let persisted: GcRunState = decode(&body, &state).unwrap();
    assert_eq!(persisted.phase, GcRunPhase::Complete);
}

#[tokio::test]
async fn retry_after_outcome_commit_accepts_the_identical_batch() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store,
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal.plan(&[object(1)]).await.unwrap();
    let deleted = ["repo/packs/1".to_owned()];
    journal.complete_batch(&deleted, 1, None).await.unwrap();

    // Model a process exit after the immutable outcome was published but
    // before the mutable state cursor reached the provider.
    journal.state.next_batch = 0;
    journal.persist_state().await.unwrap();
    journal.complete_batch(&deleted, 1, None).await.unwrap();

    assert_eq!(journal.state.next_batch, 1);
}

#[tokio::test]
async fn delete_batch_rejects_a_writer_epoch_crossing() {
    let store = Store::new(Arc::new(InMemory::new()));
    let mut journal = GcRunJournal::start(
        store,
        "repo",
        "repo",
        "repo",
        SystemTime::now(),
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    let identity = GcWriterEpoch {
        incarnation: Uuid::now_v7().to_string(),
        epoch: 10,
        direct_epoch: 0,
    };
    journal.seal_fence_epoch(identity.clone()).await.unwrap();

    journal.ensure_next_fence_epoch(identity.clone()).unwrap();
    assert!(matches!(
        journal.ensure_next_fence_epoch(GcWriterEpoch {
            incarnation: Uuid::now_v7().to_string(),
            ..identity.clone()
        }),
        Err(CrabError::Configuration { .. })
    ));
    assert!(matches!(
        journal.ensure_next_fence_epoch(GcWriterEpoch {
            direct_epoch: 2,
            ..identity.clone()
        }),
        Err(CrabError::Configuration { .. })
    ));
    assert!(matches!(
        journal.ensure_next_fence_epoch(GcWriterEpoch {
            epoch: 12,
            ..identity
        }),
        Err(CrabError::Configuration { .. })
    ));
}
