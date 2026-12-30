use crate::git::shallow_fetch_tests::eventually;
use crate::server::Server;
use crate::server::http::router;
use crate::tests::server as fixtures;
use crate::transfer_admission::INTERACTIVE_WAIT;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use crab_metadata::capsule_protocol::{CapsuleTransactionRecord, CapsuleTransactionStatus};
use crab_remote_git::RepositoryIdentity;
use crab_remote_git::RepositoryOptions;
use crab_storage::Store;
use crab_storage::StoreLayout;
use futures_util::stream::BoxStream;
use http_body_util::BodyExt;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, path::Path,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

#[derive(Clone, Copy, Debug)]
enum Fault {
    PlanReceiptRead,
    PlanIntentWrite,
    LostMarkerReply,
    LostMarkerReadback,
    LostActivationReadback,
    RejectedMarker,
    RejectedPlanCommit,
    CancelAfterHead,
    CancelAfterMarker,
    ReadinessAfterMarker,
    HoldLease,
    HoldActivationCommit,
}

#[derive(Debug)]
struct FaultStore {
    inner: Arc<dyn ObjectStore>,
    marker_prefix: String,
    root_path: String,
    committed: AtomicBool,
    fail_plan_io: AtomicBool,
    head_path: String,
    cancel: CancellationToken,
    fault: Fault,
}

impl std::fmt::Display for FaultStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("receive-fault-store")
    }
}

fn disconnected() -> object_store::Error {
    object_store::Error::Generic {
        store: "receive-fault",
        source: Box::new(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "lost reply",
        )),
    }
}

pub(crate) fn fault_plan_intent() -> (Store, impl Fn(bool)) {
    let backing = Arc::new(FaultStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        marker_prefix: "test/v2/transactions/committed/".into(),
        root_path: String::new(),
        head_path: String::new(),
        committed: AtomicBool::new(false),
        fail_plan_io: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        fault: Fault::PlanIntentWrite,
    });
    let store = Store::with_retry(
        backing.clone(),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: Duration::ZERO,
            cap: Duration::ZERO,
        },
    );
    (store, move |active| {
        backing.fail_plan_io.store(active, Ordering::SeqCst)
    })
}

pub(crate) fn fault_plan_receipt() -> (Store, impl Fn(bool)) {
    let backing = Arc::new(FaultStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        marker_prefix: String::new(),
        root_path: String::new(),
        head_path: String::new(),
        committed: AtomicBool::new(false),
        fail_plan_io: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        fault: Fault::PlanReceiptRead,
    });
    let store = Store::with_retry(
        backing.clone(),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: Duration::ZERO,
            cap: Duration::ZERO,
        },
    );
    (store, move |active| {
        backing.committed.store(false, Ordering::SeqCst);
        backing.fail_plan_io.store(active, Ordering::SeqCst);
    })
}

pub(crate) fn reject_plan_commit() -> (Store, impl Fn(bool)) {
    let backing = Arc::new(FaultStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        marker_prefix: String::new(),
        root_path: String::new(),
        head_path: String::new(),
        committed: AtomicBool::new(false),
        fail_plan_io: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        fault: Fault::RejectedPlanCommit,
    });
    let store = Store::with_retry(
        backing.clone(),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: Duration::ZERO,
            cap: Duration::ZERO,
        },
    );
    (store, move |active| {
        backing.fail_plan_io.store(active, Ordering::SeqCst);
    })
}

pub(crate) struct HeldProviderWrite(Arc<FaultStore>);

impl HeldProviderWrite {
    pub(crate) fn arm(&self) {
        self.0.fail_plan_io.store(true, Ordering::SeqCst);
    }

    pub(crate) async fn reached(&self) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !self.0.committed.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("push did not reach the held provider write");
    }

    pub(crate) fn resume(&self) {
        self.0.cancel.cancel();
    }
}

impl Drop for HeldProviderWrite {
    fn drop(&mut self) {
        self.resume();
    }
}

pub(crate) fn hold_policy_lease(prefix: &str) -> (Store, HeldProviderWrite) {
    hold_provider_write(
        Fault::HoldLease,
        crab_coordination::push_lock::internal_lock_path(
            prefix,
            crate::storage_root::POLICY_LEASE_RESOURCE,
        )
        .unwrap(),
    )
}

pub(super) fn hold_ref_lease(prefix: &str, name: &str) -> (Store, HeldProviderWrite) {
    let path = crab_coordination::push_lock::push_lock_path(prefix, name).unwrap();
    hold_provider_write(Fault::HoldLease, path)
}

pub(crate) fn hold_activation_commit() -> (Store, HeldProviderWrite) {
    hold_provider_write(Fault::HoldActivationCommit, String::new())
}

fn hold_provider_write(fault: Fault, root_path: String) -> (Store, HeldProviderWrite) {
    let backing = Arc::new(FaultStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        marker_prefix: String::new(),
        root_path,
        head_path: String::new(),
        committed: AtomicBool::new(false),
        fail_plan_io: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        fault,
    });
    (Store::new(backing.clone()), HeldProviderWrite(backing))
}

#[async_trait::async_trait]
impl ObjectStore for FaultStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        if matches!(self.fault, Fault::HoldLease)
            && location.as_ref() == self.root_path
            && self.fail_plan_io.swap(false, Ordering::SeqCst)
        {
            // Stop this attempt before it acquires the shared lease.
            // Another writer can acquire and release the same lease meanwhile.
            self.committed.store(true, Ordering::SeqCst);
            self.cancel.cancelled().await;
        }
        if matches!(self.fault, Fault::PlanIntentWrite)
            && self.fail_plan_io.load(Ordering::SeqCst)
            && location.as_ref().contains("/v2/plans/")
            && location.as_ref().ends_with("/intent.json")
        {
            return Err(disconnected());
        }
        let marker = if self.marker_prefix.is_empty() {
            location.as_ref().contains("/v2/transactions/committed/")
        } else {
            location.as_ref().starts_with(&self.marker_prefix)
        };
        // Reject the coordinator's commit CAS before either record can prove commitment.
        if matches!(self.fault, Fault::RejectedPlanCommit)
            && self.fail_plan_io.load(Ordering::SeqCst)
            && location.as_ref().contains("/v2/transactions/records/")
            && CapsuleTransactionRecord::decode(&bytes::Bytes::from(payload.clone()))
                .is_ok_and(|record| record.status() == CapsuleTransactionStatus::Committed)
        {
            return Err(disconnected());
        }
        if marker && matches!(self.fault, Fault::RejectedMarker) {
            return Err(disconnected());
        }
        let lose_activation = matches!(self.fault, Fault::LostActivationReadback)
            && location.as_ref().contains("/v2/transactions/records/")
            && CapsuleTransactionRecord::decode(&bytes::Bytes::from(payload.clone()))
                .is_ok_and(|record| record.status() == CapsuleTransactionStatus::Committed);
        if matches!(self.fault, Fault::HoldActivationCommit)
            && location.as_ref().contains("/v2/transactions/records/")
            && CapsuleTransactionRecord::decode(&bytes::Bytes::from(payload.clone()))
                .is_ok_and(|record| record.status() == CapsuleTransactionStatus::Committed)
            && self.fail_plan_io.swap(false, Ordering::SeqCst)
        {
            self.committed.store(true, Ordering::SeqCst);
            self.cancel.cancelled().await;
        }
        let result = self.inner.put_opts(location, payload, options).await?;
        if lose_activation {
            self.committed.store(true, Ordering::SeqCst);
            return Err(disconnected());
        }
        if marker && !matches!(self.fault, Fault::HoldLease) {
            self.committed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if marker
            && matches!(
                self.fault,
                Fault::LostMarkerReply | Fault::LostMarkerReadback
            )
        {
            return Err(disconnected());
        }
        if (marker && matches!(self.fault, Fault::CancelAfterMarker))
            || (location.as_ref() == self.head_path && matches!(self.fault, Fault::CancelAfterHead))
        {
            self.cancel.cancel();
        }
        Ok(result)
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if matches!(self.fault, Fault::PlanReceiptRead)
            && self.fail_plan_io.load(Ordering::SeqCst)
            && self.committed.load(Ordering::SeqCst)
            && location.as_ref().contains("/v2/plans/")
            && location.as_ref().ends_with("/terminal.json")
        {
            return Err(disconnected());
        }
        if matches!(self.fault, Fault::LostMarkerReadback)
            && self.committed.load(std::sync::atomic::Ordering::SeqCst)
            && location.as_ref().starts_with(&self.marker_prefix)
        {
            return Err(disconnected());
        }
        if matches!(self.fault, Fault::LostActivationReadback)
            && self.committed.load(Ordering::SeqCst)
            && location.as_ref().contains("/v2/transactions/records/")
        {
            return Err(disconnected());
        }
        if matches!(self.fault, Fault::ReadinessAfterMarker)
            && location.as_ref() == self.root_path
            && self
                .committed
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(disconnected());
        }
        self.inner.get_opts(location, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

async fn body() -> (Vec<u8>, String) {
    let (wire, mut oids) = publication_body(&["refs/heads/main"]).await;
    (wire, oids.remove(0))
}

const DEFINITION: &str =
    "on: push\njobs: {ci: {runs-on: ubuntu-latest, steps: [{run: echo ok}]}}\n";

async fn publication_body(roots: &[&str]) -> (Vec<u8>, Vec<String>) {
    use crate::tests::git::{git, success};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(path.join("README.md"), "fault qualification\n").unwrap();
    success(path, &["add", "README.md"]).await;
    success(path, &["commit", "-m", "fault qualification"]).await;
    let mut oids = vec![success(path, &["rev-parse", "HEAD"]).await];
    if roots.len() == 2 {
        // Neither root may accidentally retain the other as an ancestor.
        success(path, &["switch", "--orphan", "definition"]).await;
        std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
        std::fs::write(path.join(".github/workflows/ci.yml"), DEFINITION).unwrap();
        success(path, &["add", ".github/workflows/ci.yml"]).await;
        success(path, &["commit", "-m", "independent workflow"]).await;
        oids.push(success(path, &["rev-parse", "HEAD"]).await);
    }
    let pack = git(path, &["pack-objects", "--stdout", "--all"]).await;
    assert!(pack.status.success());
    let mut body = Vec::new();
    for (i, name) in roots.iter().enumerate() {
        let caps = if i == 0 { "\0report-status atomic" } else { "" };
        let command = format!("{} {} {name}{caps}\n", "0".repeat(40), oids[i]);
        body.extend_from_slice(format!("{:04x}{command}", command.len() + 4).as_bytes());
    }
    body.extend_from_slice(b"0000");
    body.extend_from_slice(&pack.stdout);
    // The HTTP publisher sees only the wire request, never the client's Git files.
    directory.close().unwrap();
    (body, oids)
}

const FAULTS: [Fault; 7] = [
    Fault::LostMarkerReply,
    Fault::LostMarkerReadback,
    Fault::LostActivationReadback,
    Fault::RejectedMarker,
    Fault::CancelAfterHead,
    Fault::ReadinessAfterMarker,
    Fault::CancelAfterMarker,
];

#[tokio::test(flavor = "multi_thread")]
async fn prepared_artifacts_preserve_plan_attribution_through_compaction() {
    verify_publication(&["refs/heads/main"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_roots_survive_checkpoint_and_gc_preview_without_granting_browse_access() {
    let event = uuid::Uuid::now_v7();
    let prefix = format!("refs/crab/actions/events/{event}");
    verify_publication(&[&format!("{prefix}/source"), &format!("{prefix}/before")]).await;
}

async fn verify_publication(roots: &[&str]) {
    use crab_remote::publication::{with_capsule_plan, with_leases};
    type TestError = Box<dyn std::error::Error + Send + Sync>;

    let (wire, oids) = publication_body(roots).await;
    let server = fixtures::fixture().await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let wire_path = directory.path().join("wire");
    std::fs::write(&wire_path, wire).unwrap();
    let mut input = std::io::BufReader::new(std::fs::File::open(wire_path).unwrap());
    let request = crab_git::receive_wire::read_request(&mut input).unwrap();
    // Exercise the shared publication owner below the user-facing receive
    // policy. For a retained capture these are the only roots of the pack.
    let names: Vec<_> = roots.iter().map(|name| name.to_string()).collect();
    let updates = request.updates;
    let plan_id = "d".repeat(64);
    let ttl = Duration::from_secs(60);
    let cancel = CancellationToken::new();
    let planned_repo = Arc::clone(&repo);
    let plan_key = plan_id.clone();
    let plan_server = Arc::clone(&server);
    let outcome = with_capsule_plan(
        &repo.store,
        &repo.layout,
        &plan_id,
        ttl,
        &cancel,
        move |cancel| {
            let plan_id = plan_key.clone();
            let server = Arc::clone(&plan_server);
            let repo = Arc::clone(&planned_repo);
            async move {
                let leased_repo = Arc::clone(&repo);
                with_leases(
                    &repo.store,
                    &repo.layout,
                    names,
                    ttl,
                    &cancel,
                    move |_, cancel| async move {
                        let view = leased_repo.open_view().await?;
                        let visibility = view.git_visibility_index().await?;
                        let repository = view
                            .git_repository(
                                leased_repo.identity.clone(),
                                server.runtime.clone(),
                                RepositoryOptions::default(),
                                4 * 1024 * 1024,
                                &cancel,
                            )
                            .await?;
                        let prepared = crab_remote::prepare::prepare_capsule(
                            repository,
                            visibility,
                            crab_git::incoming_pack::ScratchSpace::new(
                                directory.path(),
                                64_u64 * 1024 * 1024,
                            ),
                            Some(input),
                            updates,
                            BTreeMap::new(),
                            &cancel,
                            crab_remote::prepare::Options {
                                inspect_visible_tip: None,
                                subtree: None,
                                watched_directory: None,
                                retained_tips: BTreeMap::new(),
                                borrow_closures: false,
                                history: None,
                                layout: leased_repo.layout.clone(),
                                graph: crab_git::receive_plan::GraphLimits {
                                    max_ref_updates: 16,
                                    max_graph_steps: 1024,
                                    max_object_bytes: 1024 * 1024,
                                    max_read_bytes: 4 * 1024 * 1024,
                                },
                                pack: crab_git::incoming_pack::ReceiveLimits {
                                    max_pack_bytes: 4 * 1024 * 1024,
                                    max_objects: 1024,
                                    max_object_bytes: 1024 * 1024,
                                    max_inflated_bytes: 4 * 1024 * 1024,
                                    max_delta_depth: 128,
                                },
                                policy: |_: &str| crab_git::receive_plan::RefPolicy {
                                    allow_delete: true,
                                    allow_non_fast_forward: false,
                                    inspect_linear_history: false,
                                },
                            },
                        )
                        .await?;
                        let limits = crab_read::dependency_proof::DependencyProofLimits {
                            max_dependencies: 16,
                            max_total_file_bytes: 4 * 1024 * 1024,
                            max_duration: ttl,
                            lookup: crab_metadata::file_index_lookup::FileIndexLookupLimits {
                                max_files: 16,
                                max_shard_visits: 16,
                                max_shard_bytes: 4 * 1024 * 1024,
                                max_recipe_entries: 1024,
                            },
                            content: crab_read::pointer_proof::PointerProofLimits {
                                max_file_bytes: 4 * 1024 * 1024,
                                max_shard_bytes: 4 * 1024 * 1024,
                                max_xorb_bytes: 4 * 1024 * 1024,
                                max_read_bytes: 4 * 1024 * 1024,
                                max_chunks: 1024,
                                max_duration: ttl,
                            },
                        };
                        let artifacts = prepared.upload_capsule(&view, limits, &cancel).await?;
                        let outcome = artifacts.commit(Some(&plan_id), ttl, &cancel).await?;
                        Ok::<_, TestError>(outcome)
                    },
                )
                .await
            }
        },
    )
    .await
    .unwrap();
    let crab_remote::prepare::CapsuleCommitOutcome::Committed { transaction_id } = outcome else {
        panic!("successful marker must retain commitment");
    };
    let checkpoint = crab_remote::checkpoint::publish_capsule_checkpoint(
        &repo.layout,
        1,
        4 * 1024 * 1024,
        &cancel,
    )
    .await
    .unwrap();
    assert!(checkpoint.published);
    repo.invalidate().await;
    let (view, repository) = repo
        .open_capsule_repository(&server, RepositoryOptions::default(), &cancel)
        .await
        .unwrap();
    let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        &repo.store,
        &repo.layout,
        &plan_id,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(receipt.transaction().id().unwrap(), transaction_id);
    assert_eq!(repository.refs().entries.len(), roots.len());
    assert_eq!(receipt.transaction().edits().len(), roots.len());
    for (name, oid) in roots.iter().zip(&oids) {
        assert_eq!(
            repository.refs().find(name).unwrap().target.to_string(),
            *oid
        );
        assert!(
            receipt
                .transaction()
                .edits()
                .iter()
                .any(|edit| edit.ref_name() == *name
                    && edit.expected_old().is_none()
                    && edit.new_oid() == Some(oid.as_str()))
        );
    }
    let plan = crab_remote::repository_gc::plan(
        &repo.layout,
        crab_remote::repository_gc::Snapshot {
            root: view.root().root(),
            capsule_runs: view.capsule_run_pointers(),
            manifest: &view.git_snapshot().unwrap().manifest,
            protected_keys: &Default::default(),
            snapshot_at: std::time::SystemTime::now() + Duration::from_secs(7200),
            grace_period: crab_remote::repository_gc::MINIMUM_GRACE,
            reader_retirement_time: None,
            additional_objects: Vec::new(),
        },
        &cancel,
    )
    .await
    .unwrap();
    assert!(plan.source_bytes.active > 0);
    assert_eq!(plan.source_bytes.collectible, 0);
    let operation = repository
        .operation(crab_remote_git::OperationKind::Repository, &cancel)
        .await
        .unwrap();
    for (oid, (path, expected)) in oids.iter().zip([
        ("README.md", "fault qualification\n"),
        (".github/workflows/ci.yml", DEFINITION),
    ]) {
        let snapshot = repository
            .snapshot(
                &crab_remote_git::Revision::from_oid_hex(oid).unwrap(),
                &operation,
            )
            .await
            .unwrap();
        let content = snapshot
            .read_blob(&crab_remote_git::GitPath::new(path).unwrap(), &operation)
            .await
            .unwrap();
        assert_eq!(content.bytes.as_ref(), expected.as_bytes());
    }
    operation.finish(Ok(())).await.unwrap();
    if roots.iter().all(|name| crate::git::actions_event_ref(name)) {
        use crab_remote_git::{OperationKind, Revision, RevisionError};
        for git in [
            repo.open_current(&server, RepositoryOptions::default(), &cancel)
                .await
                .unwrap(),
            repo.open(&server, &cancel).await.unwrap().git,
        ] {
            assert!(git.refs().entries.is_empty());
            let op = git
                .operation(OperationKind::Resolve, &cancel)
                .await
                .unwrap();
            for (name, oid) in roots.iter().zip(&oids) {
                for (revision, expected) in [
                    (Revision::Reference((*name).into()), RevisionError::NotFound),
                    (
                        Revision::from_oid_hex(oid).unwrap(),
                        RevisionError::NotReachable,
                    ),
                ] {
                    assert!(matches!(git.resolve(&revision, &op).await,
                        Err(crab_remote_git::Error::Revision {reason}) if reason == expected));
                }
            }
            op.finish(Ok(())).await.unwrap();
        }
    }
    let mut replayed = false;
    let blocked = with_capsule_plan(
        &repo.store,
        &repo.layout,
        &plan_id,
        ttl,
        &cancel,
        |_| async {
            replayed = true;
            Ok::<_, TestError>(())
        },
    )
    .await;
    assert!(!replayed);
    assert!(matches!(
        blocked
            .unwrap_err()
            .downcast_ref::<crab_metadata::error::MetadataError>(),
        Some(crab_metadata::error::MetadataError::PlanAlreadyAttempted { .. })
    ));
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

fn push(body: Body) -> Request {
    Request::builder()
        .method("POST")
        .uri("/team/repo.git/git-receive-pack")
        .header("host", "localhost:8788")
        .header("content-type", "application/x-git-receive-pack-request")
        .body(body)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn unfinished_pushes_do_not_keep_others_from_pushing() {
    let (body, oid) = body().await;
    let server = fixtures::fixture().await;
    let places = server.spool_admission.local_capacity();
    let unfinished: Vec<_> = (0..2 * places)
        .map(|_| {
            let body = futures_util::stream::pending::<std::io::Result<axum::body::Bytes>>();
            let request = push(Body::from_stream(body));
            tokio::spawn(router(Arc::clone(&server)).oneshot(request))
        })
        .collect();
    // Those without a place wait before they take any disk space.
    let free = 8 * 1024 - 16 * places as u64;
    eventually(|| server.local_staging.available_mebibytes() == free).await;
    let request = router(Arc::clone(&server)).oneshot(push(Body::from(body)));
    assert_eq!(request.await.unwrap().status(), StatusCode::OK);
    assert_eq!(server.local_staging.available_mebibytes(), free);
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    assert_eq!(repo.ref_oid("refs/heads/main").await.unwrap(), Some(oid));
    for request in unfinished {
        request.abort();
    }
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_waits_for_disk_space() {
    let (body, _) = body().await;
    let server = fixtures::fixture().await;
    let staging = &server.local_staging;
    let held = staging
        .reserve(staging.available_bytes(), &server.cancellation)
        .unwrap();
    let receive = router(Arc::clone(&server)).oneshot(push(Body::from(body)));
    tokio::pin!(receive);
    let early = tokio::time::timeout(Duration::from_millis(500), &mut receive).await;
    assert!(early.is_err());
    drop(held);
    assert_eq!(receive.await.unwrap().status(), StatusCode::OK);
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_waits_for_the_slot_of_another_one_but_not_for_fetches() {
    let (body, oid) = body().await;
    let server = fixtures::fixture().await;
    let mut pushes = Vec::new();
    let mut fetches = Vec::new();
    for _ in 0..server.receive_admission.local_capacity() {
        pushes.push(server.acquire_receive(&server.cancellation).await.unwrap());
        fetches.push(
            server
                .acquire_git_transfer(&server.cancellation)
                .await
                .unwrap(),
        );
    }
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let receive = router(Arc::clone(&server)).oneshot(push(Body::from(body)));
    tokio::pin!(receive);
    // Git reports a refusal at once, so a push outwaits the requests of a browser.
    let patience = INTERACTIVE_WAIT + Duration::from_millis(500);
    assert!(tokio::time::timeout(patience, &mut receive).await.is_err());
    assert_eq!(repo.ref_oid("refs/heads/main").await.unwrap(), None);
    drop(pushes.pop().unwrap());
    let response = receive.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(repo.ref_oid("refs/heads/main").await.unwrap(), Some(oid));
    for permit in fetches {
        permit.release().await;
    }
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_receive_replays_an_identical_wire_request_from_its_receipt() {
    let (body, oid) = body().await;
    let server = fixtures::fixture().await;
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/git/team/repo.git/git-receive-pack")
            .header("host", "localhost:8788")
            .header("content-type", "application/x-git-receive-pack-request")
            .body(Body::from(body.clone()))
            .unwrap()
    };

    let first = router(Arc::clone(&server))
        .oneshot(request())
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = first.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&first_body).contains("ok refs/heads/main"));

    let replay = router(Arc::clone(&server))
        .oneshot(request())
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    let replay_body = replay.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&replay_body).contains("ok refs/heads/main"));

    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let view = repo.open_view().await.unwrap();
    assert_eq!(view.refs().get("refs/heads/main"), Some(&oid));
    assert_eq!(
        repo.store
            .list_prefix(&repo.layout.repo_path("v2/plans"))
            .await
            .unwrap()
            .len(),
        2
    );

    server.cancellation.cancel();
    server.receives.close();
    server.receives.wait().await;
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires stock Git and agent-browser Chromium with the embedded UI built"]
async fn commit_issue_closure_recovers_from_a_committed_default_ref_receipt() {
    use crate::tests::{
        git::{success, with_http_token},
        http::{Harness, browser::Browser},
    };
    use reqwest::Method;
    use serde_json::{Value, json};

    const ROOT: &str = "/api/repos/team/private";
    let backing = Arc::new(FaultStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        marker_prefix: "test/v2/transactions/committed/".into(),
        root_path: String::new(),
        head_path: String::new(),
        committed: AtomicBool::new(false),
        fail_plan_io: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        fault: Fault::PlanReceiptRead,
    });
    let h = Harness::new_with_store(false, false, Store::new(backing.clone())).await;
    h.initialize_directory().await;
    let alice = h.login().await;
    h.write(
        Method::PUT,
        &format!("{ROOT}/settings/branch-protections"),
        &alice,
        json!({"expected_version":0,"rules":[]}),
    )
    .await
    .error_for_status()
    .unwrap();
    for title in ["Close from stock Git", "Close from browser commit"] {
        h.write(
            Method::POST,
            &format!("{ROOT}/issues"),
            &alice,
            json!({
                "request_id":uuid::Uuid::now_v7(),"title":title,"body":""
            }),
        )
        .await
        .error_for_status()
        .unwrap();
    }
    let credential: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({
                "owner":"team", "repository":"private", "access":"write"
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = credential["token"].as_str().unwrap();
    let remote = format!("{}/git/team/private.git", h.origin);
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    success(path, &["commit", "--allow-empty", "-m", "Initial commit"]).await;
    assert!(with_http_token(path, token, &["push", &remote, "main"]).await);
    success(path, &["switch", "-c", "topic"]).await;
    success(
        path,
        &["commit", "--allow-empty", "-m", "Fixes #1 and `fixes #2`."],
    )
    .await;
    let closing = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["commit", "--allow-empty", "-m", "Follow-up commit"]).await;
    let tip = success(path, &["rev-parse", "HEAD"]).await;
    assert!(with_http_token(path, token, &["push", &remote, "topic"]).await);
    let issue = format!("{ROOT}/issues/1");
    assert_eq!(h.json(&issue, &alice).await["state"], "open");
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    // The writes that the last pushes left must not hit the fault.
    repo.push_log.flushed().await;

    backing.committed.store(false, Ordering::SeqCst);
    backing.fail_plan_io.store(true, Ordering::SeqCst);
    // The push log closes issues together with its refs. It takes no ref with such a
    // long name, so this push publishes directly and only its receipt says so.
    let long = format!("topic:refs/heads/{}", "n".repeat(126));
    let _acknowledged = with_http_token(path, token, &["push", &remote, "topic:main", &long]).await;
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(tip.as_str())
    );
    assert_eq!(h.json(&issue, &alice).await["state"], "open");
    backing.fail_plan_io.store(false, Ordering::SeqCst);

    let issue_two = format!("{ROOT}/issues/2");
    assert_eq!(h.json(&issue_two, &alice).await["state"], "open");
    let written: Value = h
        .write(
            Method::POST,
            &format!("{ROOT}/contents"),
            &alice,
            json!({
                "request_id": uuid::Uuid::new_v4(),
                "branch":"refs/heads/main", "expected_head":tip, "path_hex":"726561646d652e6d64",
                "content":"Changed in the browser.\n", "message":"Resolves: #2"
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let activity = h.json(&format!("{issue_two}/activity"), &alice).await;
    assert_eq!(activity["items"][0]["action"]["commit"], written["commit"]);
    assert_eq!(h.json(&issue, &alice).await["state"], "open");

    crate::repository::commit_closures::recover(&h.server, &repo)
        .await
        .unwrap();
    let closed = h.json(&issue, &alice).await;
    assert_eq!(closed["state_reason"], "completed");
    let activity = h.json(&format!("{issue}/activity"), &alice).await;
    assert_eq!(
        activity["items"][0]["action"],
        json!({"kind":"issue_closed","reason":"completed","commit":closing})
    );
    assert_eq!(activity["items"][0]["actor"]["name"], "Alice");

    let browser = Browser::new("commit-issue-closure");
    browser
        .run(&["open", &format!("{}/team/private/issues/1", h.origin)])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--fn", &format!(
        "[...document.querySelectorAll('.conversation-activity')].some(event => event.textContent.includes('closed as completed') && event.querySelector('a[href=\"/team/private/commit/{closing}\"]')?.textContent === '{}')", &closing[..7]
    )]).await;
    drop(browser);

    h.write(
        Method::PATCH,
        &issue,
        &alice,
        json!({"version":closed["version"],"state":"open"}),
    )
    .await
    .error_for_status()
    .unwrap();
    crate::repository::commit_closures::recover(&h.server, &repo)
        .await
        .unwrap();
    assert_eq!(h.json(&issue, &alice).await["state"], "open");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receive_faults_preserve_exact_commit_outcomes_and_repair_on_restart() {
    let (body, oid) = body().await;
    for fault in FAULTS {
        exercise(fixtures::fixture().await, fault, &body, &oid).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fresh isolated RustFS prefixes and environment credentials"]
async fn receive_faults_rustfs() {
    let bucket = std::env::var("QUALIFICATION_BUCKET").unwrap();
    let prefix = std::env::var("QUALIFICATION_PREFIX").unwrap();
    assert!(prefix.starts_with("qualification/http-receive-"));
    let store =
        crab_storage::build_static_env_store(&bucket, crab_storage::StorageProviderKind::S3)
            .unwrap();
    let domain = format!("{prefix}/draining-writer");
    let writer = crab_coordination::GcFenceLease::acquire_writer(
        store.inner(),
        &domain,
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let heartbeat =
        crab_coordination::GcFenceHeartbeat::spawn(&writer, cancel.clone(), Duration::from_secs(1));
    cancel.cancel();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let other = crab_coordination::GcFenceLease::acquire_writer(
        store.inner(),
        &domain,
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    heartbeat.stop().await;
    writer.release().await.unwrap();
    other.release().await.unwrap();
    let sweep = crab_coordination::GcFenceLease::acquire_sweep(
        store.inner(),
        &domain,
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    sweep.release().await.unwrap();
    let (body, oid) = body().await;
    for (index, fault) in FAULTS.into_iter().enumerate() {
        let mut server = fixtures::fixture().await;
        let repo = Arc::get_mut(&mut server)
            .unwrap()
            .repositories
            .get_mut(&("team".into(), "repo".into()))
            .unwrap();
        let prefix = format!("{prefix}/{index}");
        repo.layout = StoreLayout::new(store.clone(), prefix.clone());
        repo.store = store.clone();
        repo.config.bucket = bucket.clone();
        repo.config.prefix = prefix.clone();
        repo.identity = RepositoryIdentity::new(format!("s3:{bucket}"), prefix, 1).unwrap();
        crab_write::capsule_protocol::initialize(
            &repo.layout,
            blake3::hash(repo.config.prefix.as_bytes())
                .to_hex()
                .as_ref(),
            "refs/heads/main",
        )
        .await
        .unwrap();
        exercise(server, fault, &body, &oid).await;
    }
}

async fn exercise(mut server: Arc<Server>, fault: Fault, body: &[u8], oid: &str) {
    let cancel = server.cancellation.clone();
    let repo = Arc::get_mut(&mut server)
        .unwrap()
        .repositories
        .get_mut(&("team".into(), "repo".into()))
        .unwrap();
    let origin = repo.store.clone();
    let origin_layout = repo.layout.clone();
    let config = repo.config.clone();
    let identity = repo.identity.clone();
    let faulty = Store::with_retry(
        Arc::new(FaultStore {
            inner: Arc::clone(origin.inner()),
            marker_prefix: format!("{}/", repo.layout.capsule_committed_transactions_prefix()),
            root_path: repo.layout.capsule_root_path().to_string(),
            committed: AtomicBool::new(false),
            fail_plan_io: AtomicBool::new(false),
            head_path: repo
                .layout
                .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                    "refs/heads/main",
                ))
                .to_string(),
            cancel,
            fault,
        }),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: Duration::ZERO,
            cap: Duration::ZERO,
        },
    );
    repo.store = faulty.clone();
    repo.layout = StoreLayout::new(faulty, repo.config.prefix.clone());
    let response = router(Arc::clone(&server))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/git/team/repo.git/git-receive-pack")
                .header("host", "localhost:8788")
                .header("content-type", "application/x-git-receive-pack-request")
                .body(Body::from(body.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let response = response.into_body().collect().await.unwrap().to_bytes();
    let acknowledged = matches!(
        fault,
        Fault::LostMarkerReply
            | Fault::CancelAfterHead
            | Fault::CancelAfterMarker
            | Fault::ReadinessAfterMarker
    );
    let committed = matches!(
        fault,
        Fault::LostMarkerReply
            | Fault::LostMarkerReadback
            | Fault::LostActivationReadback
            | Fault::RejectedMarker
            | Fault::CancelAfterHead
            | Fault::CancelAfterMarker
            | Fault::ReadinessAfterMarker
    );
    if acknowledged {
        assert_eq!(status, StatusCode::OK, "{fault:?}");
        assert!(String::from_utf8_lossy(&response).contains("ok refs/heads/main"));
    } else {
        assert!(!status.is_success(), "{fault:?}");
    }
    assert!(!String::from_utf8_lossy(&response).contains("ng refs/heads/main"));
    server.cancellation.cancel();
    server.receives.close();
    server.receives.wait().await;
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
    let view = crab_read::capsule_protocol::open_view(
        &origin_layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 4 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        view.refs().get("refs/heads/main").map(String::as_str),
        committed.then_some(oid),
        "{fault:?}"
    );
    for domain in [origin_layout.global_prefix(), origin_layout.repo_prefix()] {
        let sweep = crab_coordination::GcFenceLease::acquire_sweep(
            origin.inner(),
            domain,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        sweep.release().await.unwrap();
    }
    let mut restarted = fixtures::fixture().await;
    let repo = Arc::get_mut(&mut restarted)
        .unwrap()
        .repositories
        .get_mut(&("team".into(), "repo".into()))
        .unwrap();
    repo.store = origin.clone();
    repo.layout = origin_layout.clone();
    repo.config = config;
    repo.identity = identity;
    let response = router(Arc::clone(&restarted))
        .oneshot(
            Request::builder()
                .uri("/api/repos/team/repo/refs")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{fault:?}");
    let value: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        value["refs"].as_array().unwrap().len(),
        usize::from(committed),
        "{fault:?}"
    );
    if committed {
        assert_eq!(value["refs"][0]["oid"], oid);
    }
    if matches!(fault, Fault::LostMarkerReadback) {
        let retry = router(Arc::clone(&restarted))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/git/team/repo.git/git-receive-pack")
                    .header("host", "localhost:8788")
                    .header("content-type", "application/x-git-receive-pack-request")
                    .body(Body::from(body.to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retry.status(), StatusCode::OK, "retry after {fault:?}");
        let retry_body = retry.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&retry_body).contains("ok refs/heads/main"));
    } else if !committed {
        let retry = router(Arc::clone(&restarted))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/git/team/repo.git/git-receive-pack")
                    .header("host", "localhost:8788")
                    .header("content-type", "application/x-git-receive-pack-request")
                    .body(Body::from(body.to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            retry.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "ambiguous retry after {fault:?} must remain unreplayed"
        );
        let current = restarted
            .repositories
            .get(&("team".into(), "repo".into()))
            .unwrap();
        let view = current.open_view().await.unwrap();
        assert!(!view.refs().contains_key("refs/heads/main"));
    }
    let blob = router(Arc::clone(&restarted))
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/repos/team/repo/blob?rev={oid}&path=README.md"
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        blob.status(),
        if committed {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        },
        "{fault:?}"
    );
    if !committed {
        restarted.cancellation.cancel();
        restarted.finish_maintenance().await.unwrap();
        restarted.shutdown_runtimes().await.unwrap();
        return;
    }
    assert_eq!(
        blob.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"fault qualification\n"
    );
    restarted.cancellation.cancel();
    restarted.finish_maintenance().await.unwrap();
    restarted.shutdown_runtimes().await.unwrap();
}
