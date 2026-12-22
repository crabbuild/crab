use super::*;
use crate::mutation::tests::{capsule_fixture, coordinated_put, read};
use crab_metadata::capsule_protocol::RootRecord;

#[derive(Default)]
struct Operations(AtomicUsize);

impl crab_storage::StorageObserver for Operations {
    fn started(&self, _: crab_storage::StorageOperation) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn finished(&self, _: crab_storage::StorageObservation) {}
}

fn take_cached(coordinator: &Coordinator, repository: &Repository) -> CachedBranchState {
    let key = format!("{}\0refs/heads/main", repository.config.name);
    coordinator.admission.refs.lock().unwrap()[&key]
        .state
        .take_latest()
        .unwrap()
}

fn observe(repository: &mut Repository) -> Arc<Operations> {
    let operations = Arc::new(Operations::default());
    repository.layout = crab_storage::StoreLayout::with_global_prefix(
        repository
            .layout
            .store()
            .clone()
            .with_storage_observer(operations.clone()),
        repository.layout.repo_prefix().to_owned(),
        repository.layout.global_prefix().to_owned(),
    );
    operations
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_logical_checkpoint_reuses_verified_branch_without_storage_reads() {
    let (mut repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&coordinator, &repository, &cancel, "before", b"retained").await;
    let cached = take_cached(&coordinator, &repository);
    assert!(
        cached
            .tree
            .directories
            .values()
            .any(|directory| directory.delta_anchor.is_some())
    );
    let root = checkpoint(&repository, &cancel).await;
    let operations = observe(&mut repository);
    let cached = revalidate_cached_branch(
        &repository,
        "refs/heads/main",
        &root,
        Some(cached),
        Some(&root),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        operations.0.load(Ordering::Relaxed),
        0,
        "the successful logical checkpoint already verified this exact root and branch"
    );
    assert_eq!(
        cached.transaction.as_ref(),
        root.record()
            .root()
            .compacted_ref_transactions()
            .get("refs/heads/main")
    );
    let frontier = cached.capsule_frontier.unwrap();
    assert!(frontier.matches_root(root.record()));
    assert_eq!((frontier.count, frontier.bytes), (0, 0));
    assert!(
        cached
            .tree
            .directories
            .values()
            .all(|directory| directory.delta_anchor.is_none()
                && directory.delta_ancestors.is_empty())
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_reuse_falls_back_for_a_different_root_or_branch_tip() {
    let (mut repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&coordinator, &repository, &cancel, "before", b"before").await;
    let old_cached = take_cached(&coordinator, &repository);
    let old_root = checkpoint(&repository, &cancel).await;
    coordinated_put(&coordinator, &repository, &cancel, "newer", b"newer").await;
    let current_cached = take_cached(&coordinator, &repository);
    let current_root = checkpoint(&repository, &cancel).await;
    let operations = observe(&mut repository);

    let current = revalidate_cached_branch(
        &repository,
        "refs/heads/main",
        &current_root,
        Some(current_cached),
        Some(&old_root),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        operations.0.load(Ordering::Relaxed) > 0,
        "a different root must reload authenticated checkpoint metadata even when the tip matches"
    );
    assert_eq!(
        current.tip.unwrap().to_string(),
        current_root.record().root().refs()["refs/heads/main"]
    );

    operations.0.store(0, Ordering::Relaxed);
    assert!(
        revalidate_cached_branch(
            &repository,
            "refs/heads/main",
            &current_root,
            Some(old_cached),
            Some(&current_root),
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        operations.0.load(Ordering::Relaxed) > 0,
        "an exact receipt must not bless a cached tree for a different branch tip"
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_reuse_preserves_competing_ref_writes_before_publication() {
    let (mut repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&coordinator, &repository, &cancel, "before", b"before").await;
    let cached = take_cached(&coordinator, &repository);
    let committed_root = checkpoint(&repository, &cancel).await;

    let competitor = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&competitor, &repository, &cancel, "competing", b"competing").await;
    let base = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .unwrap();
    assert_eq!(
        base.record().digest(),
        committed_root.record().digest(),
        "ordinary publication advances a ref head without replacing the root"
    );
    let operations = observe(&mut repository);
    let cached = revalidate_cached_branch(
        &repository,
        "refs/heads/main",
        &base,
        Some(cached),
        Some(&committed_root),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(operations.0.load(Ordering::Relaxed), 0);
    let lease = RefLease::acquire(&repository, "refs/heads/main", &cancel)
        .await
        .unwrap();
    let current = prepared_parent_is_current(
        &repository,
        "refs/heads/main",
        cached.tip,
        cached.transaction.as_deref(),
    )
    .await
    .unwrap();
    lease.release().await;
    assert!(
        !current,
        "the live parent check must reject the optimistic checkpoint position"
    );

    let key = format!("{}\0refs/heads/main", repository.config.name);
    let queue = Arc::clone(&coordinator.admission.refs.lock().unwrap()[&key]);
    queue.state.store(
        cached.tip,
        cached.transaction,
        Arc::try_unwrap(cached.manifest).unwrap_or_else(|manifest| (*manifest).clone()),
        cached.tree,
        cached.batches_since_checkpoint,
        cached.capsule_frontier,
    );
    coordinated_put(&coordinator, &repository, &cancel, "after", b"after").await;
    coordinator.shutdown().await;
    competitor.shutdown().await;
    runtime.shutdown().await;

    let cold = Repository::new(repository.config.clone(), repository.store.clone()).unwrap();
    let cold_runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    for name in ["before", "competing", "after"] {
        assert_eq!(
            read(&cold, Arc::clone(&cold_runtime), &cancel, name)
                .await
                .as_ref(),
            name.as_bytes()
        );
    }
    cold_runtime.shutdown().await;
}

async fn checkpoint(
    repository: &Repository,
    cancel: &CancellationToken,
) -> crab_metadata::capsule_protocol::RootSnapshot {
    crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &repository.layout,
        1,
        MAX_CAPSULE_READ_BYTES,
        u64::MAX,
        cancel,
    )
    .await
    .unwrap()
    .committed
    .unwrap()
    .0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_checkpoint_shares_the_existing_manifest_budget() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&coordinator, &repository, &cancel, "retained", b"data").await;
    coordinator.shutdown().await;
    let (_, checkpoint) = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &repository.layout,
        1,
        MAX_CAPSULE_READ_BYTES,
        u64::MAX,
        &cancel,
    )
    .await
    .unwrap()
    .committed
    .unwrap();
    let bytes = checkpoint.retained_metadata_bytes().unwrap();
    let scheduler = Arc::new(CheckpointScheduler::new(
        cancel.child_token(),
        Metrics::new().unwrap(),
    ));
    let retained = scheduler.retain_checkpoint(checkpoint.clone()).unwrap();
    assert_eq!(
        scheduler.manifest_bytes.available_permits(),
        MAX_WARM_BRANCH_STATE_BYTES - bytes
    );
    drop(retained);
    assert_eq!(
        scheduler.manifest_bytes.available_permits(),
        MAX_WARM_BRANCH_STATE_BYTES
    );
    let _occupied = Arc::clone(&scheduler.manifest_bytes)
        .acquire_many_owned(MAX_WARM_BRANCH_STATE_BYTES as u32)
        .await
        .unwrap();
    assert!(scheduler.retain_checkpoint(checkpoint.clone()).is_none());
    drop(_occupied);
    let _blocked = Arc::clone(&scheduler.physical_permits)
        .acquire_owned()
        .await
        .unwrap();
    let retained = scheduler.retain_checkpoint(checkpoint).unwrap();
    scheduler.schedule_physical(&repository, Some(retained));
    assert_eq!(
        scheduler.manifest_bytes.available_permits(),
        MAX_WARM_BRANCH_STATE_BYTES - bytes
    );
    scheduler.shutdown().await;
    assert_eq!(
        scheduler.manifest_bytes.available_permits(),
        MAX_WARM_BRANCH_STATE_BYTES
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn physical_jobs_coalesce_bound_admission_and_drain_on_shutdown() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let scheduler = Arc::new(CheckpointScheduler::new(cancel, Metrics::new().unwrap()));
    let _blocked = Arc::clone(&scheduler.physical_permits)
        .acquire_owned()
        .await
        .unwrap();
    scheduler.schedule_physical(&repository, None);
    scheduler.schedule_physical(&repository, None);
    assert_eq!(scheduler.active.load(Ordering::Acquire), 1);
    for index in 0..MAX_TRACKED_REFS {
        let mut other = repository.clone();
        other.config.name = format!("physical-job-{index}");
        scheduler.schedule_physical(&other, None);
    }
    assert_eq!(scheduler.active.load(Ordering::Acquire), MAX_TRACKED_REFS);
    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .unwrap();
    assert_eq!(scheduler.active.load(Ordering::Acquire), 0);
    assert!(scheduler.physical_repositories.lock().unwrap().is_empty());
    scheduler.schedule_physical(&repository, None);
    assert_eq!(scheduler.active.load(Ordering::Acquire), 0);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_physical_checkpoint_preserves_newer_writes_and_cold_reads() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    for index in 0..64_u32 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("object-{index}"),
            &index.to_le_bytes(),
        )
        .await;
    }
    let (root, before) = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &repository.layout,
        1,
        MAX_CAPSULE_READ_BYTES,
        u64::MAX,
        &cancel,
    )
    .await
    .unwrap()
    .committed
    .unwrap();
    let retained = coordinator
        .checkpoints
        .retain_checkpoint(before.clone())
        .unwrap();
    coordinator
        .checkpoints
        .schedule_physical(&repository, Some(retained));
    for index in 64..104_u32 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("object-{index}"),
            &index.to_le_bytes(),
        )
        .await;
    }
    coordinator.checkpoints.wait_idle().await;
    let after_root = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .unwrap();
    let after = crab_metadata::capsule_protocol::load_layered_checkpoint(
        &repository.layout,
        after_root.record().root().checkpoint().unwrap(),
        MAX_CAPSULE_READ_BYTES,
    )
    .await
    .unwrap();
    assert_ne!(after_root.record().digest(), root.record().digest());
    assert_eq!(
        after_root.record().root().refs(),
        root.record().root().refs()
    );
    assert_eq!(
        after.cold_clone_object_set_digest(),
        before.cold_clone_object_set_digest()
    );
    assert!(after.pack_count().unwrap() < before.pack_count().unwrap());
    coordinator.shutdown().await;
    runtime.shutdown().await;
    let cold = Repository::new(repository.config.clone(), repository.store.clone()).unwrap();
    let cold_runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    for index in 0..104_u32 {
        assert_eq!(
            read(
                &cold,
                Arc::clone(&cold_runtime),
                &cancel,
                &format!("object-{index}")
            )
            .await
            .as_ref(),
            index.to_le_bytes()
        );
    }
    cold_runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_physical_job_merges_the_newest_checkpoint() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    for index in 0..64_u32 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("object-{index}"),
            &index.to_le_bytes(),
        )
        .await;
    }
    let queued = checkpoint(&repository, &cancel).await;
    let retained = coordinator.checkpoints.retain_checkpoint(
        crab_metadata::capsule_protocol::load_layered_checkpoint(
            &repository.layout,
            queued.record().root().checkpoint().unwrap(),
            MAX_CAPSULE_READ_BYTES,
        )
        .await
        .unwrap(),
    );
    let blocked = Arc::clone(&coordinator.checkpoints.physical_permits)
        .acquire_owned()
        .await
        .unwrap();
    coordinator
        .checkpoints
        .schedule_physical(&repository, retained);
    coordinated_put(&coordinator, &repository, &cancel, "newer", b"retained").await;
    let newest = checkpoint(&repository, &cancel).await;
    drop(blocked);
    coordinator.checkpoints.wait_idle().await;
    let observed = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .unwrap();
    let [before, after] = [&newest, &observed].map(|root| root.record().root());
    assert_eq!(after.refs(), before.refs());
    assert!(after.checkpoint().unwrap().pack_count() < before.checkpoint().unwrap().pack_count());
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "newer").await,
        Bytes::from_static(b"retained")
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

/// One checkpoint per write, so the second one lists two similar packs.
async fn two_checkpoints(repository: &Repository, cancel: &CancellationToken) -> [RootRecord; 2] {
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        Default::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&coordinator, repository, cancel, "first", b"data").await;
    let first = checkpoint(repository, cancel).await;
    coordinated_put(&coordinator, repository, cancel, "second", b"data").await;
    let second = checkpoint(repository, cancel).await;
    coordinator.shutdown().await;
    runtime.shutdown().await;
    [first, second].map(|root| root.record().clone())
}

fn unmeasurable_scratch() -> Metrics {
    Metrics::new_with_scratch_path("missing-scratch".into()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn physical_work_is_due_only_with_packs_to_merge_and_measured_scratch() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let mut checkpoints = Vec::new();
    for root in two_checkpoints(&repository, &cancel).await {
        checkpoints.push(
            crab_metadata::capsule_protocol::load_layered_checkpoint(
                &repository.layout,
                root.root().checkpoint().unwrap(),
                MAX_CAPSULE_READ_BYTES,
            )
            .await
            .unwrap(),
        );
    }
    let due = |metrics| {
        let scheduler = CheckpointScheduler::new(cancel.child_token(), metrics);
        checkpoints
            .iter()
            .map(|checkpoint| scheduler.physical_is_due(checkpoint))
            .collect::<Vec<_>>()
    };
    assert_eq!(due(Metrics::new().unwrap()), [false, true]);
    assert_eq!(due(unmeasurable_scratch()), [false, false]);
    runtime.shutdown().await;
}

#[tokio::test]
async fn idle_maintenance_merges_packs_only_with_measured_scratch() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    two_checkpoints(&repository, &cancel).await;
    let packs_after_idle_pass = async |metrics| {
        repository.maintenance.begin();
        let (epoch, idle) = repository.maintenance.finish(&cancel).unwrap();
        let tasks = TaskTracker::new();
        tokio::time::pause();
        crate::repository::schedule_readability(&repository, idle, epoch, &tasks, metrics);
        // Let the pass start its idle delay, then skip that delay.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::time::resume();
        tasks.close();
        tasks.wait().await;
        let root = crab_metadata::capsule_protocol::load_root(&repository.layout)
            .await
            .unwrap();
        root.record().root().checkpoint().unwrap().pack_count()
    };
    assert_eq!(packs_after_idle_pass(unmeasurable_scratch()).await, 2);
    assert_eq!(packs_after_idle_pass(Metrics::new().unwrap()).await, 1);
    runtime.shutdown().await;
}
