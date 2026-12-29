use super::*;
use std::{sync::Arc, time::Duration};

use crate::{
    repository::{MaintenanceSchedule, MaintenanceTrigger, Repository},
    server::Server,
    tests::server as fixtures,
};
use crab_metadata::capsule_protocol::{
    BrowseIndexes, Capsule, CapsuleRefEdit, CapsuleTransaction, load_root,
};

async fn indexed_fixture() -> (Arc<Server>, Arc<Repository>) {
    let server = fixtures::fixture_without_cells().await;
    let repository = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    crate::tests::git::publish_blob_at_current(&repository.layout, b"source probe fixture\n").await;
    crab_remote::browse_indexes::ensure(
        &repository.layout,
        &repository.identity,
        Arc::clone(&server.runtime),
        server.options,
        2 * 1024 * 1024 * 1024,
        None,
        &server.cancellation,
    )
    .await
    .unwrap();
    (server, repository)
}

/// Publish a tag on the default branch, so that no index names the current refs.
async fn publish_tag(repository: &Repository) {
    let root = load_root(&repository.layout).await.unwrap();
    let view = open_view(&repository.layout).await.unwrap();
    let oid = view.refs()["refs/heads/main"].clone();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/tags/probe",
            None,
            Some(oid),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    crab_write::capsule_protocol::publish(&repository.layout, root, &transaction, capsule)
        .await
        .unwrap();
    repository.expire_browse_probe().await;
}

#[tokio::test]
async fn unchanged_projection_reconciliation_does_not_publish_a_mutation() {
    let server = fixtures::fixture().await;
    let repository = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    crate::tests::git::publish_blob_at_current(&repository.layout, b"Stable projection\n").await;
    crab_remote::browse_indexes::ensure(
        &repository.layout,
        &repository.identity,
        Arc::clone(&server.runtime),
        server.options,
        2 * 1024 * 1024 * 1024,
        None,
        &server.cancellation,
    )
    .await
    .unwrap();
    let context = || crate::repository::maintenance::ProjectionContext {
        repository_id: repository.id,
        client: server.cells.as_ref().map(|router| (**router).clone()),
        metrics: server.metrics.clone(),
        identity: repository.identity.clone(),
        runtime: Arc::clone(&server.runtime),
        options: server.options,
        probes: repository.browse_probes.clone(),
        push_log: Arc::clone(&repository.push_log),
        demand: Default::default(),
    };
    reconcile(&repository.layout, context(), &server.cancellation)
        .await
        .unwrap();
    let cell = server.cells().unwrap().repository(repository.id).unwrap();
    let before = cell
        .client
        .query::<projection::GetProjectionState>(&cell.target, None, projection::ProjectionState)
        .await
        .unwrap()
        .receipt;
    reconcile(&repository.layout, context(), &server.cancellation)
        .await
        .unwrap();
    let after = cell
        .client
        .query::<projection::GetProjectionState>(&cell.target, None, projection::ProjectionState)
        .await
        .unwrap()
        .receipt;
    assert_eq!(after, before);
    fixtures::close(&server).await;
}

#[tokio::test]
async fn source_probe_observes_ref_only_publication_and_same_state_index_changes() {
    let (server, repository) = indexed_fixture().await;
    let first = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    let root = load_root(&repository.layout).await.unwrap();
    publish_tag(&repository).await;
    assert_eq!(
        load_root(&repository.layout).await.unwrap().etag(),
        root.etag()
    );
    let changed = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    assert_ne!(first.source_token, changed.source_token);
    assert!(changed.path_state_hash.is_none());
    crab_remote::browse_indexes::ensure(
        &repository.layout,
        &repository.identity,
        Arc::clone(&server.runtime),
        server.options,
        2 * 1024 * 1024 * 1024,
        None,
        &server.cancellation,
    )
    .await
    .unwrap();
    repository.expire_browse_probe().await;
    let complete = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    assert_eq!(changed.journal_state_digest, complete.journal_state_digest);
    assert!(complete.path_state_hash.is_some());
    let partial = BrowseIndexes::new(
        complete.journal_state_digest.clone(),
        complete.commit_graph_hash.clone().unwrap(),
        None,
    )
    .unwrap();
    repository
        .store
        .put_overwrite(
            &repository.layout.capsule_browse_indexes_path(),
            partial.encode().unwrap(),
        )
        .await
        .unwrap();
    repository.expire_browse_probe().await;
    let partial = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    fixtures::close(&server).await;
    assert_eq!(
        (partial.journal_state_digest, partial.path_state_hash),
        (complete.journal_state_digest, None)
    );
}

#[tokio::test]
async fn source_probe_revalidates_corruption_after_invalidation_or_scrub_expiry() {
    for invalidate in [false, true] {
        let (server, repository) = indexed_fixture().await;
        let source = current_source(&repository, &server, &server.cancellation)
            .await
            .unwrap();
        let path = repository
            .layout
            .bulk_manifest_path("path-state", source.path_state_hash.as_deref().unwrap());
        repository.store.delete(&path).await.unwrap();
        if invalidate {
            repository.invalidate().await;
        } else {
            repository
                .projection_source
                .lock()
                .await
                .as_mut()
                .unwrap()
                .verified -= crate::integrity::SCRUB_INTERVAL;
        }
        let result = current_source(&repository, &server, &server.cancellation).await;
        fixtures::close(&server).await;
        assert!(
            matches!(
                result,
                Err(crate::Error::Remote(crab_remote_git::Error::Corrupt {
                    stage: crab_remote_git::CorruptionStage::PathState
                }))
            ),
            "invalidate={invalidate}"
        );
    }
}

#[tokio::test]
async fn source_probe_honors_cancellation_and_preserves_invalid_record_errors() {
    let (server, repository) = indexed_fixture().await;
    current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        current_source(&repository, &server, &cancelled).await,
        Err(crate::Error::Remote(crab_remote_git::Error::Cancelled))
    ));
    repository
        .store
        .put_overwrite(
            &repository.layout.capsule_browse_indexes_path(),
            bytes::Bytes::from_static(b"invalid"),
        )
        .await
        .unwrap();
    repository.expire_browse_probe().await;
    let result = current_source(&repository, &server, &server.cancellation).await;
    fixtures::close(&server).await;
    assert!(matches!(result, Err(crate::Error::BrowseIndexes(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_burst_queues_one_rebuild_without_reserving_capacity_and_repair_wakes_it() {
    let (server, repository) = indexed_fixture().await;
    let schedule = |trigger| repository.schedule_maintenance(&server, trigger);
    assert_eq!(
        schedule(MaintenanceTrigger::BranchMove).await.unwrap(),
        MaintenanceSchedule::Started
    );
    repository.finish_maintenance().await.unwrap();
    let permits = server.maintenance_admission.available_permits();
    assert_eq!(
        schedule(MaintenanceTrigger::BranchMove).await.unwrap(),
        MaintenanceSchedule::Started
    );
    let deadline = repository.maintenance.lock().await.next_move;
    assert_eq!(
        schedule(MaintenanceTrigger::BranchMove).await.unwrap(),
        MaintenanceSchedule::Running
    );
    {
        let state = repository.maintenance.lock().await;
        assert!(state.wake.is_some());
        assert_eq!(state.next_move, deadline);
        assert_eq!(server.maintenance_admission.available_permits(), permits);
    }
    assert_eq!(
        schedule(MaintenanceTrigger::Repair).await.unwrap(),
        MaintenanceSchedule::Running
    );
    assert!(repository.maintenance.lock().await.wake.is_none());
    repository.finish_maintenance().await.unwrap();
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn background_poll_respects_the_branch_rebuild_deadline() {
    let (server, repository) = indexed_fixture().await;
    let source = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    repository
        .schedule_maintenance(&server, MaintenanceTrigger::BranchMove)
        .await
        .unwrap();
    repository.finish_maintenance().await.unwrap();
    let permits = server.maintenance_admission.available_permits();
    repository
        .schedule_maintenance(&server, MaintenanceTrigger::Poll(&source))
        .await
        .unwrap();
    assert!(repository.maintenance_running().await);
    assert!(repository.maintenance.lock().await.wake.is_some());
    assert_eq!(server.maintenance_admission.available_permits(), permits);
    fixtures::close(&server).await;
}

/// Whether the stored indexes name the current refs.
async fn has_indexes(server: &Server, repository: &Repository) -> bool {
    let source = current_source(repository, server, &server.cancellation);
    source.await.unwrap().path_state_hash.is_some()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_after_a_push_leaves_costly_indexes_to_the_next_reader() {
    let (server, repository) = indexed_fixture().await;
    let finished = async || {
        while repository.maintenance_running().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    repository
        .index_demand
        .built(Duration::from_secs(60), false);
    publish_tag(&repository).await;
    let push = repository.schedule_maintenance(&server, MaintenanceTrigger::BranchMove);
    push.await.unwrap();
    finished().await;
    let after_push = has_indexes(&server, &repository).await;
    // The reader gets a pass of its own, although this one just ended.
    let read = repository.schedule_maintenance(&server, MaintenanceTrigger::Repair);
    let read = read.await.unwrap();
    finished().await;
    let after_read = has_indexes(&server, &repository).await;
    fixtures::close(&server).await;
    assert_eq!(
        (after_push, read, after_read),
        (false, MaintenanceSchedule::Started, true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_pass_that_a_reader_wakes_builds_costly_indexes() {
    let (server, repository) = indexed_fixture().await;
    let schedule = |trigger| repository.schedule_maintenance(&server, trigger);
    schedule(MaintenanceTrigger::BranchMove).await.unwrap();
    repository.finish_maintenance().await.unwrap();
    repository
        .index_demand
        .built(Duration::from_secs(60), false);
    publish_tag(&repository).await;
    schedule(MaintenanceTrigger::BranchMove).await.unwrap();
    schedule(MaintenanceTrigger::Repair).await.unwrap();
    repository.finish_maintenance().await.unwrap();
    let is_built = has_indexes(&server, &repository).await;
    fixtures::close(&server).await;
    assert!(is_built);
}

#[tokio::test]
async fn a_poll_comes_again_while_a_costly_index_build_rests() {
    let (server, repository) = indexed_fixture().await;
    let source = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    repository
        .index_demand
        .built(Duration::from_secs(60), false);
    let scheduled = repository
        .schedule_maintenance(&server, MaintenanceTrigger::Poll(&source))
        .await
        .unwrap();
    fixtures::close(&server).await;
    assert_eq!(scheduled, MaintenanceSchedule::Deferred);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_index_build_still_brings_the_refs_to_the_cell() {
    let mut server = fixtures::fixture().await;
    let limits = crab_remote_git::ObjectLimits {
        max_path_state_bytes: 1,
        ..server.options.object_limits()
    };
    Arc::get_mut(&mut server).unwrap().options =
        crab_remote_git::RepositoryOptions::new(limits, server.options.operation_limits()).unwrap();
    let repository = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    crate::tests::git::publish_blob_at_current(&repository.layout, b"Too large\n").await;
    let pass = repository.schedule_maintenance(&server, MaintenanceTrigger::Repair);
    pass.await.unwrap();
    let pass = repository.finish_maintenance().await;
    let source = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    let cell = state(&server.cells().unwrap(), repository.id)
        .await
        .unwrap();
    fixtures::close(&server).await;
    assert_eq!(
        (pass.is_err(), cell.source_token),
        (true, Some(source.source_token))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_brings_the_refs_to_the_cell_while_a_failed_index_build_rests() {
    let server = fixtures::fixture().await;
    let repository = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    crate::tests::git::publish_blob_at_current(&repository.layout, b"Only refs\n").await;
    repository.index_demand.built(Duration::from_secs(60), true);
    let pass = repository.schedule_maintenance(&server, MaintenanceTrigger::Repair);
    pass.await.unwrap();
    repository.finish_maintenance().await.unwrap();
    let is_indexed = has_indexes(&server, &repository).await;
    let source = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    let cell = state(&server.cells().unwrap(), repository.id)
        .await
        .unwrap();
    fixtures::close(&server).await;
    assert_eq!(
        (is_indexed, cell.source_token),
        (false, Some(source.source_token))
    );
}

#[tokio::test]
async fn completed_maintenance_reuses_exact_source_until_repair() {
    let (server, repository) = indexed_fixture().await;
    let source = current_source(&repository, &server, &server.cancellation)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if repository
                .schedule_maintenance(&server, MaintenanceTrigger::Poll(&source))
                .await
                .unwrap()
                == MaintenanceSchedule::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        repository
            .schedule_maintenance(&server, MaintenanceTrigger::Poll(&source))
            .await
            .unwrap(),
        MaintenanceSchedule::Completed
    );
    assert_eq!(
        repository
            .schedule_maintenance(&server, MaintenanceTrigger::Repair)
            .await
            .unwrap(),
        MaintenanceSchedule::Started
    );
    fixtures::close(&server).await;
}

#[tokio::test]
async fn contended_generation_owner_cannot_prove_completed_maintenance() {
    let (server, repository) = indexed_fixture().await;
    let lease = crab_coordination::PushLock::acquire_internal(
        repository.store.inner(),
        repository.layout.repo_prefix(),
        crab_coordination::GIT_GENERATION_OWNER_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let ready = crate::repository::maintenance::run(
        repository.layout.clone(),
        Arc::clone(&server.maintenance_admission),
        server.cancellation.clone(),
        crate::repository::maintenance::Pass::BackgroundMaintenance,
        None,
        None,
        Some(crate::repository::maintenance::ProjectionContext {
            repository_id: repository.id,
            client: None,
            metrics: server.metrics.clone(),
            identity: repository.identity.clone(),
            runtime: Arc::clone(&server.runtime),
            options: server.options,
            probes: repository.browse_probes.clone(),
            push_log: Arc::clone(&repository.push_log),
            demand: Default::default(),
        }),
    )
    .await
    .unwrap();
    lease.release().await.unwrap();
    fixtures::close(&server).await;
    assert!(ready.is_none());
}
