use std::{sync::Arc, time::SystemTime};

use crab_coordination::GcFenceLease;
use crab_metadata::{
    capsule_protocol::{RepositoryRoot, load_root},
    manifests::Manifest,
};
use crab_read::capsule_protocol::{open_git_view_from_root, open_view_from_root_for_repack};
use crab_remote::repository_gc::{self, MINIMUM_GRACE, Snapshot};

use super::*;
use crate::{
    repository::GIT_VIEW_LIMITS,
    tests::{git::history_with_blob, server as fixtures},
};

async fn retain(
    server: &Server,
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
) -> Result<Option<RetainedRead>, GitError> {
    let Some(claim) = checkpoint(server, layout, view).await? else {
        return Ok(None);
    };
    Ok(Some(
        adopt(&server.content_retention, layout, &claim).await?,
    ))
}

async fn publish(layout: &StoreLayout<Store>) -> Vec<gix_hash::ObjectId> {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        CapsuleVisibilityDelta,
    };
    use crab_metadata::git_visibility::GitVisibilityEdit;
    let root = load_root(layout).await.unwrap();
    let history = history_with_blob(b"retained");
    let objects = history
        .object_ids
        .iter()
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap())
        .collect();
    let tip = history.oids[0].clone();
    let name = "refs/heads/main";
    let edit = CapsuleRefEdit::new(name, None, Some(tip.clone()), None);
    let transaction = CapsuleTransaction::new(root.record().digest(), vec![edit]).unwrap();
    let visible = GitVisibilityEdit::from_replacement_objects(None, tip, history.object_ids);
    let delta = CapsuleVisibilityDelta::new([(name.to_owned(), visible)].into()).unwrap();
    let section = CapsuleSection::new(CapsuleSectionKind::VisibilityDelta, delta.encode().unwrap());
    let capsule = Capsule::build(&transaction, vec![history.pack], vec![section]).unwrap();
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .unwrap();
    objects
}

async fn open(layout: &StoreLayout<Store>) -> CapsuleRepositoryView {
    let root = load_root(layout).await.unwrap();
    open_git_view_from_root(layout, root, GIT_VIEW_LIMITS)
        .await
        .unwrap()
}

// Model the marking pass after all old references and checkpoint history
// have gone. Advancing only the preview clock isolates claim protection
// from the independent age grace. Never reclaim against this synthetic root.
async fn collectible(layout: &StoreLayout<Store>, path: &object_store::path::Path) -> bool {
    let sweep = GcFenceLease::acquire_sweep(
        layout.store().inner(),
        layout.repo_prefix(),
        Duration::from_secs(90),
    )
    .await
    .unwrap();
    let root = load_root(layout).await.unwrap();
    let empty =
        RepositoryRoot::initial(root.record().root().repository_id(), "refs/heads/main").unwrap();
    let snapshot = Snapshot {
        root: &empty,
        capsule_runs: &[],
        manifest: &Manifest::default_for_repo("refs/heads/main"),
        protected_keys: &Default::default(),
        snapshot_at: SystemTime::now() + MINIMUM_GRACE + Duration::from_secs(60),
        grace_period: MINIMUM_GRACE,
        reader_retirement_time: None,
        additional_objects: vec![],
    };
    let plan = repository_gc::plan(layout, snapshot, &CancellationToken::new()).await;
    sweep.release().await.unwrap();
    let plan = plan.unwrap();
    plan.candidate_paths().any(|candidate| candidate == path)
}

async fn prepare(
    entry: &Repository,
    access: Access,
    view: &CapsuleRepositoryView,
    objects: Vec<gix_hash::ObjectId>,
) -> Prepared {
    let tip = gix_hash::ObjectId::from_hex(view.refs()["refs/heads/main"].as_bytes()).unwrap();
    let selection = crab_read::FetchSelection::Planned(Box::new(crab_read::PackPlan {
        wants: vec![tip],
        common_haves: vec![],
        filter: crab_read::UploadPackFilter::None,
        include_tags: false,
        object_ids: objects,
        versions: vec![],
        completed: None,
        shallow: vec![],
        unshallow: vec![],
    }));
    let placement = entry.identity.placement_generation();
    access
        .preflight(&selection, placement, view.git_capture_digest(), false)
        .await
        .unwrap()
}

async fn repack(layout: &StoreLayout<Store>, stop: &CancellationToken) {
    let root = load_root(layout).await.unwrap();
    let view = open_view_from_root_for_repack(layout, root, GIT_VIEW_LIMITS)
        .await
        .unwrap();
    crab_remote::checkpoint::repack_capsule_repository_from_view(layout, &view, 64 << 20, stop)
        .await
        .unwrap();
}

async fn owner(store: Store) -> (Arc<Server>, Arc<Repository>, Access) {
    let mut server = fixtures::fixture_with_cells(store).await;
    let entry = server.repositories.values()[0].clone();
    let proof = server
        .cells()
        .unwrap()
        .repository_owner(entry.id)
        .await
        .unwrap();
    let access = Access::Owner {
        repository: entry.id,
        epoch: proof.epoch,
    };
    Arc::get_mut(&mut server)
        .unwrap()
        .route_test_repository_owners(proof.node);
    (server, entry, access)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_reopens_after_issuer_shutdown_and_repack_without_live_ref_reads() {
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let (server, entry, access) = owner(Store::new(requests.clone())).await;
    let objects = publish(&entry.layout).await;
    let view = open(&entry.layout).await;
    let path = entry
        .layout
        .capsule_path(view.capsule_run_pointers()[0].hash());
    let job = prepare(&entry, access, &view, objects.clone()).await;
    let frame = issue(&server, &entry, access, &view, job, None)
        .await
        .unwrap()
        .unwrap();
    drop(view);
    drop(entry);
    fixtures::close(&server).await;
    drop(server);

    let peer = requests.peer();
    let worker = fixtures::fixture_with_store(Store::new(peer.clone())).await;
    let entry = worker.repositories.values()[0].clone();
    let layout = &entry.layout;
    let snapshot = frame.decode().unwrap();
    assert_eq!(snapshot.selection.objects, objects);
    let claim = &snapshot.header.claim;
    assert!(!collectible(layout, &path).await);
    let retained = adopt(&worker.content_retention, layout, claim)
        .await
        .unwrap();
    assert!(
        adopt(&worker.content_retention, layout, claim)
            .await
            .is_err()
    );
    let cancel = CancellationToken::new();
    let count = run_pinned(&retained, &cancel, async |stop| {
        repack(layout, &stop).await;
        assert!(!collectible(layout, &path).await);
        peer.take();
        let pack = generate(&worker, &entry, &snapshot, &stop).await?;
        let reads = peer.take();
        assert!(reads.iter().any(|(_, key)| key == path.as_ref()));
        assert!(reads.iter().all(|(verb, key)| *verb != "LIST"
            && key != layout.capsule_root_path().as_ref()
            && !key.starts_with(layout.capsule_ref_heads_prefix().as_ref())
            && !key.starts_with(layout.capsule_transactions_prefix().as_ref())
            && !key.starts_with(layout.capsule_committed_transactions_prefix().as_ref())));
        Ok(pack.object_count())
    })
    .await
    .unwrap();
    assert_eq!(count as usize, objects.len());
    drop(retained);
    fixtures::close(&worker).await;
    assert!(collectible(layout, &path).await);
}

#[tokio::test]
async fn a_missing_retained_run_cannot_be_replaced_by_the_repacked_tip() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let (server, entry, access) = owner(store).await;
    let layout = &entry.layout;
    let objects = publish(layout).await;
    let view = open(layout).await;
    let path = layout.capsule_path(view.capsule_run_pointers()[0].hash());
    let job = prepare(&entry, access, &view, objects).await;
    let frame = issue(&server, &entry, access, &view, job, None)
        .await
        .unwrap()
        .unwrap();
    let cancel = CancellationToken::new();
    repack(layout, &cancel).await;
    // Inject loss in the disposable provider while the same tip remains
    // available through the newer checkpoint.
    layout.store().delete(&path).await.unwrap();
    assert_eq!(open(layout).await.refs(), view.refs());
    assert!(matches!(
        worker(&server, frame, &cancel).await,
        Err(GitError::Read(_))
    ));
    fixtures::close(&server).await;
}

#[tokio::test]
async fn worker_rejects_damaged_frames_and_stale_proofs_before_adoption() {
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let (server, entry, access) = owner(Store::new(requests.clone())).await;
    let objects = publish(&entry.layout).await;
    let view = open(&entry.layout).await;
    let job = prepare(&entry, access, &view, objects).await;
    let frame = issue(&server, &entry, access, &view, job, None)
        .await
        .unwrap()
        .unwrap();
    requests.take();
    for size in [0, 4, 7, 8, frame.bytes.len() - 1] {
        let bytes = frame.bytes[..size].to_vec();
        assert!(
            Frame {
                expected: blake3::hash(&bytes),
                bytes
            }
            .decode()
            .is_err()
        );
    }
    let mut damaged = frame.bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(
        Frame {
            expected: frame.expected,
            bytes: damaged
        }
        .decode()
        .is_err()
    );
    let mut header = frame.decode().unwrap().header;
    let original = header.issuer.node.generation.clone();
    header.issuer.node.generation.push_str("-stale");
    assert!(matches!(
        verify_issuer(&server, &entry, &header).await,
        Err(GitError::Busy)
    ));
    header.issuer.node.generation = original;
    header.catalog_epoch += 1;
    assert!(matches!(
        verify_issuer(&server, &entry, &header).await,
        Err(GitError::Busy)
    ));
    assert!(requests.take().is_empty());
    drop(
        adopt(&server.content_retention, &entry.layout, &header.claim)
            .await
            .unwrap(),
    );
    fixtures::close(&server).await;
}

#[tokio::test]
async fn a_sweep_crossing_registration_invalidates_either_domain() {
    let server = fixtures::fixture_without_cells().await;
    let entry = server.repositories.values()[0].clone();
    let layout = &entry.layout;
    let selected = open(layout).await;
    let lookup = selected
        .pointer_catalog_lookup(layout, MAX_CATALOG_BYTES)
        .unwrap();
    for domain in [layout.repo_prefix(), layout.global_prefix()] {
        let capture = Capture::observe(&server, layout).await.unwrap();
        let sweep =
            GcFenceLease::acquire_sweep(layout.store().inner(), domain, Duration::from_secs(90))
                .await
                .unwrap();
        sweep.release().await.unwrap();
        assert!(
            capture
                .checkpoint(layout, &selected, &lookup)
                .await
                .is_err()
        );
    }
    fixtures::close(&server).await;
}

#[tokio::test]
async fn a_completed_repack_prevents_new_claims_for_the_old_view() {
    let server = fixtures::fixture_without_cells().await;
    let entry = server.repositories.values()[0].clone();
    let layout = &entry.layout;
    publish(layout).await;
    let selected = open(layout).await;
    repack(layout, &CancellationToken::new()).await;
    assert!(
        !selected
            .git_capture_is_current(layout, MAX_HEADS)
            .await
            .unwrap()
    );
    assert!(
        checkpoint(&server, layout, &selected)
            .await
            .unwrap()
            .is_none()
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_one_worker_can_adopt_the_same_revision() {
    let server = fixtures::fixture_without_cells().await;
    let entry = server.repositories.values()[0].clone();
    let layout = &entry.layout;
    publish(layout).await;
    let view = open(layout).await;
    let claim = checkpoint(&server, layout, &view).await.unwrap().unwrap();
    let first = ReadRetentionSession::default();
    let second = ReadRetentionSession::default();
    let (a, b) = tokio::join!(
        adopt(&first, layout, &claim),
        adopt(&second, layout, &claim)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let retained = a.or(b).unwrap();
    fixtures::close(&server).await;
    retained.pin().unwrap().ensure_valid().unwrap();
    drop(retained);
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
    assert!(
        adopt(&ReadRetentionSession::default(), layout, &claim)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_run_claim_has_bounded_storage_cost_through_release() {
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let server = fixtures::fixture_with_store(Store::new(requests.clone())).await;
    let entry = server.repositories.values()[0].clone();
    let layout = &entry.layout;
    publish(layout).await;
    let view = open(layout).await;
    requests.take();
    let claim = checkpoint(&server, layout, &view).await.unwrap().unwrap();
    let retained = adopt(&server.content_retention, layout, &claim)
        .await
        .unwrap();
    drop(retained);
    server.content_retention.shutdown().await.unwrap();
    let mut verbs = requests
        .take()
        .into_iter()
        .map(|(verb, _)| verb)
        .collect::<Vec<_>>();
    verbs.sort_unstable();
    // Observe and validate both domains, check the root and listing, verify
    // both uploads, create the claim, check provider time, transfer and release.
    let expected = [["GET"; 8].as_slice(), &["HEAD", "LIST"], &["PUT"; 6]].concat();
    assert_eq!(verbs, expected);
    fixtures::close(&server).await;
}

#[tokio::test(start_paused = true)]
async fn a_deadline_drains_the_worker_and_rejects_late_success() {
    let server = fixtures::fixture_without_cells().await;
    let entry = server.repositories.values()[0].clone();
    let view = open(&entry.layout).await;
    let retained = retain(&server, &entry.layout, &view)
        .await
        .unwrap()
        .unwrap();
    let cancel = CancellationToken::new();
    let drained = std::cell::Cell::new(false);
    let result = run_pinned(&retained, &cancel, async |stop| {
        stop.cancelled().await;
        drained.set(true);
        Ok(())
    })
    .await;
    assert!(matches!(result, Err(GitError::Cancelled)) && drained.get());
    drop(retained);
    fixtures::close(&server).await;
}

#[tokio::test]
async fn shutdown_cannot_release_a_live_read_or_return_its_bytes() {
    let server = fixtures::fixture_without_cells().await;
    let entry = server.repositories.values()[0].clone();
    let layout = &entry.layout;
    publish(layout).await;
    let view = open(layout).await;
    let path = layout.capsule_path(view.capsule_run_pointers()[0].hash());
    let retained = retain(&server, layout, &view).await.unwrap().unwrap();
    let cancel = CancellationToken::new();
    let drained = std::cell::Cell::new(false);
    let worker = run_pinned(&retained, &cancel, async |stop| {
        stop.cancelled().await;
        tokio::task::yield_now().await;
        assert!(!collectible(layout, &path).await);
        drained.set(true);
        Ok(())
    });
    let (result, shutdown) = tokio::join!(biased; worker, server.content_retention.shutdown());
    shutdown.unwrap();
    assert!(matches!(result, Err(GitError::Cancelled)) && drained.get());
    assert!(retained.pin().is_err());
    drop(retained);
    fixtures::close(&server).await;
    assert!(collectible(layout, &path).await);
}

#[tokio::test]
async fn handoff_fences_the_old_result_even_with_a_live_claim() {
    let mut server = fixtures::fixture().await;
    let entry = server.repositories.values()[0].clone();
    let proof = server
        .cells()
        .unwrap()
        .repository_owner(entry.id)
        .await
        .unwrap();
    let access = Access::Owner {
        repository: entry.id,
        epoch: proof.epoch,
    };
    let mut peer = proof.node.clone();
    peer.generation.push_str("-replacement");
    Arc::get_mut(&mut server)
        .unwrap()
        .route_test_repository_owners(proof.node);
    verify_owner(&server, &entry, access).await.unwrap();
    let objects = publish(&entry.layout).await;
    let view = open(&entry.layout).await;
    let job = prepare(&entry, access, &view, objects.clone()).await;
    let cancel = CancellationToken::new();
    assert!(
        execute(&server, &entry, access, &view, job.clone(), &cancel)
            .await
            .unwrap()
            .is_none()
    );
    let frame = issue(&server, &entry, access, &view, job, None)
        .await
        .unwrap()
        .unwrap();
    let pack = worker(&server, frame, &cancel).await.unwrap();
    assert_eq!(pack.object_count() as usize, objects.len());
    drop(pack);
    let stale = Access::Owner {
        repository: entry.id,
        epoch: proof.epoch + 1,
    };
    assert!(matches!(
        verify_owner(&server, &entry, stale).await,
        Err(GitError::Busy)
    ));
    let retained = retain(&server, &entry.layout, &view)
        .await
        .unwrap()
        .unwrap();
    let result = run_pinned(&retained, &cancel, async |_| {
        Arc::get_mut(&mut server)
            .unwrap()
            .route_test_repository_owners(peer);
        verify_owner(&server, &entry, access).await
    })
    .await;
    assert!(matches!(result, Err(GitError::Busy)));
    drop(retained);
    fixtures::close(&server).await;
}

#[cfg(unix)]
#[path = "retention_process_tests.rs"]
mod process;
