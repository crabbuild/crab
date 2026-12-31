use crate::tests::git::{git, success};

mod faults;
pub(crate) use faults::{
    fault_plan_intent, fault_plan_receipt, hold_activation_commit, hold_policy_lease,
    reject_plan_commit,
};
mod sdk;

use crate::auth::Principal;
use crate::catalog::CatalogStore;
use crate::git::shallow_fetch_tests::eventually;
use crate::server::Server;
use crate::server::http::router;
use crate::storage_root::StorageRoot;
use crate::tests::server as fixtures;
use axum::extract::Request;
use axum::http::StatusCode;
use base64::Engine;
use crab_remote_git::RepositoryIdentity;
use crab_storage::{Store, StoreLayout};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[test]
fn scratch_failures_keep_their_http_classification_through_io_wrappers() {
    use axum::response::IntoResponse;
    use crab_git::incoming_pack::{IncomingPackError, ScratchError};

    for (source, status) in [
        (
            ScratchError::Capacity {
                required: 9,
                capacity: 8,
            },
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            ScratchError::Io(std::io::ErrorKind::StorageFull.into()),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let error = IncomingPackError::Io(std::io::Error::other(source));
        assert_eq!(
            crate::git::receive::ReceiveError::from(error)
                .into_response()
                .status(),
            status
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_push_ends_when_its_client_stops_sending() {
    use futures_util::StreamExt as _;
    let part = axum::body::Bytes::from_static(b"part");
    let sent = futures_util::stream::iter([Ok::<_, std::io::Error>(part.clone())]);
    let body = axum::body::Body::from_stream(sent.chain(futures_util::stream::pending()));
    let mut body = body.into_data_stream();
    let cancel = CancellationToken::new();
    let received = super::next_chunk(&mut body, &cancel).await.unwrap();
    assert_eq!(received, Some(part));
    let stalled = super::next_chunk(&mut body, &cancel).await;
    assert!(matches!(stalled, Err(super::ReceiveError::Stalled)));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unfinished_push_reserves_twice_the_disk_space_that_it_filled() {
    use futures_util::StreamExt as _;
    use tower::ServiceExt;
    let server = fixtures::fixture().await;
    let part = axum::body::Bytes::from(vec![0; 17 * 1024 * 1024]);
    let sent = futures_util::stream::iter([Ok::<_, std::io::Error>(part)]);
    let body = axum::body::Body::from_stream(sent.chain(futures_util::stream::pending()));
    let request = Request::builder()
        .method("POST")
        .uri("/team/repo.git/git-receive-pack")
        .header("host", "localhost:8788")
        .header("content-type", "application/x-git-receive-pack-request")
        .body(body)
        .unwrap();
    let client = tokio::spawn(router(Arc::clone(&server)).oneshot(request));
    eventually(|| server.local_staging.available_mebibytes() == 8 * 1024 - 2 * 17).await;
    client.abort();
    fixtures::close(&server).await;
}

#[tokio::test]
async fn disconnected_receive_drains_intake_and_returns_transfer_capacity() {
    use axum::body::Body;
    use tower::ServiceExt;
    let server = fixtures::fixture().await;
    let request = Request::builder()
        .method("POST")
        .uri("/git/team/repo.git/git-receive-pack")
        .header("host", "localhost:8788")
        .header("content-type", "application/x-git-receive-pack-request")
        .body(Body::from_stream(futures_util::stream::pending::<
            std::result::Result<axum::body::Bytes, std::io::Error>,
        >()))
        .unwrap();
    let places = server.push_admission.available_permits();
    let app = router(Arc::clone(&server));
    let client = tokio::spawn(app.oneshot(request));
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.receives.is_empty() || server.local_staging.available_mebibytes() == 8 * 1024 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.push_admission.available_permits(), places - 1);
    assert_eq!(server.local_staging.available_mebibytes(), 8 * 1024 - 16);
    client.abort();
    let _ = client.await;
    server.receives.close();
    tokio::time::timeout(Duration::from_secs(2), server.receives.wait())
        .await
        .unwrap();
    assert_eq!(server.push_admission.available_permits(), places);
    assert_eq!(server.local_staging.available_mebibytes(), 8 * 1024);
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let view = repo.open_view().await.unwrap();
    assert!(view.refs().is_empty() && view.capsules().is_empty());
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[test]
fn a_push_without_room_for_its_packs_can_be_retried() {
    use axum::response::IntoResponse;
    let busy = crab_remote_git::Error::ResponseSpaceBusy;
    let response = super::ReceiveError::from(crab_read::ReadError::from(busy)).into_response();
    assert_eq!(response.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_sized_push_reserves_only_its_declared_length() {
    use tower::ServiceExt;
    struct Declared(u64);
    impl http_body::Body for Declared {
        type Data = axum::body::Bytes;
        type Error = std::io::Error;
        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<std::io::Result<http_body::Frame<Self::Data>>>> {
            std::task::Poll::Pending
        }
        fn size_hint(&self) -> http_body::SizeHint {
            http_body::SizeHint::with_exact(self.0)
        }
    }
    let server = fixtures::fixture().await;
    let before = server.local_staging.available_bytes();
    let request = Request::builder()
        .method("POST")
        .uri("/git/team/repo.git/git-receive-pack")
        .header("host", "localhost:8788")
        .header("content-type", "application/x-git-receive-pack-request")
        .body(axum::body::Body::new(Declared(4096)))
        .unwrap();
    let client = tokio::spawn(router(Arc::clone(&server)).oneshot(request));
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.local_staging.available_bytes() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.local_staging.available_bytes(), before - 4096);
    client.abort();
    let _ = client.await;
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn native_http_push_publishes_exact_objects_and_rejects_rewrites_atomically() {
    for branch in ["main", "trunk"] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        exercise(
            catalogued_server(StorageRoot::memory(store, "native-http")).await,
            branch,
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn action_source_serializes_with_git_before_taking_the_policy_lease() {
    let (store, gate) = hold_policy_lease("source/team/repo");
    let server = catalogued_server(StorageRoot::memory(store, "source")).await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let source =
        super::ActionSource::capture(&repo, uuid::Uuid::now_v7(), &"a".repeat(40)).unwrap();
    gate.arm();
    let capture = source.with_leases(&server, &repo, Default::default(), |_, _| async { Ok(()) });
    let observe = async {
        gate.reached().await;
        let excluded = repo.git_publication.try_lock().is_err();
        gate.resume();
        excluded
    };
    let (result, excluded) = tokio::join!(capture, observe);
    result.unwrap();
    assert!(excluded && repo.git_publication.try_lock().is_ok());
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_publishes_while_a_full_server_makes_room_for_other_cells() {
    use crate::cells::runtime::TestRuntime;
    use uuid::Uuid;

    let (store, gate) = faults::hold_ref_lease("full/team/repo", "refs/heads/main");
    let root = StorageRoot::memory(store, "full");
    let mut server = catalogued_server_on(root, TestRuntime::start_full(2).await).await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let client = server.cells().unwrap().clone();
    let owner = client.repository_owner(repo.id).await.unwrap();
    let state = Arc::get_mut(&mut server).unwrap();
    state.route_test_repository_owners(owner.node);
    // Only direct pushes take the provider lease that pauses this test.
    let direct = super::fence::hold_refs(&server, &repo)
        .await
        .unwrap()
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/team/repo.git", listener.local_addr().unwrap());
    let http = tokio::spawn(axum::serve(listener, router(server.clone())).into_future());
    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    success(path, &["init", "-b", "main", "--object-format=sha1", "."]).await;
    success(path, &["commit", "--allow-empty", "-m", "base"]).await;

    gate.arm();
    let make_room = async {
        gate.reached().await;
        for _ in 0..4 {
            client.initialize(Uuid::now_v7()).await.unwrap();
        }
        gate.resume();
    };
    let push = ["push", &url, "main"];
    tokio::join!(success(path, &push), make_room);
    drop(direct);
    let tip = success(path, &["rev-parse", "HEAD"]).await;
    let published = success(path, &["ls-remote", &url, "refs/heads/main"]).await;
    assert!(published.starts_with(&tip));
    http.abort();
    let _ = http.await;
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disjoint_pushes_publish_while_a_reader_fetches_the_previous_tip() {
    let (store, gate) = hold_policy_lease("concurrent/team/repo");
    let server = catalogued_server(StorageRoot::memory(store, "concurrent")).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/team/repo.git", listener.local_addr().unwrap());
    let app = router(server.clone());
    let http = tokio::spawn(axum::serve(listener, app).into_future());
    let writer = tempfile::tempdir().unwrap();
    let reader = tempfile::tempdir().unwrap();
    let path = writer.path();
    success(path, &["init", "-b", "main", "--object-format=sha1", "."]).await;
    std::fs::write(path.join("file"), "base").unwrap();
    success(path, &["add", "file"]).await;
    success(path, &["commit", "-m", "base"]).await;
    let base = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["push", &url, "main", "main:refs/heads/side"]).await;
    success(reader.path(), &["clone", &url, "."]).await;
    std::fs::write(path.join("file"), "next").unwrap();
    success(path, &["commit", "-am", "next"]).await;
    let next = success(path, &["rev-parse", "HEAD"]).await;

    gate.arm();
    let push = async |branch: &str| {
        success(path, &["push", &url, &format!("main:refs/heads/{branch}")]).await
    };
    let overlap = async {
        gate.reached().await;
        let read = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while server.receives.len() < 2 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("second push did not overlap the held publication");
            success(reader.path(), &["fetch", "origin"]).await;
            assert_eq!(
                success(reader.path(), &["rev-parse", "origin/main"]).await,
                base
            );
            gate.resume();
        };
        tokio::join!(push("side"), read);
    };
    tokio::join!(push("main"), overlap);
    success(reader.path(), &["pull", "--ff-only"]).await;
    for name in ["HEAD", "origin/side"] {
        assert_eq!(success(reader.path(), &["rev-parse", name]).await, next);
    }
    success(reader.path(), &["fsck", "--strict"]).await;
    http.abort();
    let _ = http.await;
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_receive_exceeds_the_default_repository_budget() {
    let server = fixtures::fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let import_path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let mut child = Command::new("git")
            .current_dir(import_path)
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for index in 0..10_050 {
            let body = format!("blob-{index}");
            writeln!(input, "blob\nmark :{}\ndata {}", index + 1, body.len()).unwrap();
            writeln!(input, "{body}").unwrap();
        }
        writeln!(input, "commit refs/heads/main").unwrap();
        writeln!(
            input,
            "committer Receive test <receive@example.invalid> 0 +0000"
        )
        .unwrap();
        writeln!(input, "data 4\nbase").unwrap();
        for index in 0..10_050 {
            writeln!(input, "M 100644 :{} file-{index}", index + 1).unwrap();
        }
        writeln!(input).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
    })
    .await
    .unwrap();

    success(path, &["push", &url, "main"]).await;
    let tree = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/tree?rev=main&limit=1"
    ))
    .await
    .unwrap();
    assert_eq!(tree.status(), reqwest::StatusCode::OK);

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn native_http_receive_rejects_locked_paths_even_when_the_tip_reverts() {
    let server = fixtures::fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(path.join("locked.bin"), "original\n").unwrap();
    success(path, &["add", "locked.bin"]).await;
    success(path, &["commit", "-m", "base"]).await;
    let base = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["push", &url, "main"]).await;

    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let manager = crab_lfs::LfsLockManager::lfs(repo.store.clone(), &repo.config.prefix);
    manager.lock("locked.bin", "another-subject").await.unwrap();
    std::fs::write(path.join("locked.bin"), "changed\n").unwrap();
    success(path, &["commit", "-am", "change locked path"]).await;
    std::fs::write(path.join("locked.bin"), "original\n").unwrap();
    success(path, &["commit", "-am", "revert locked path"]).await;
    let rejected = git(path, &["push", &url, "main"]).await;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("path is locked by another user"));
    assert!(
        success(path, &["ls-remote", &url, "refs/heads/main"])
            .await
            .starts_with(&base)
    );

    manager.force_unlock("locked.bin").await.unwrap();
    manager.lock("locked.bin", "operator").await.unwrap();
    success(path, &["push", &url, "main"]).await;

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated local RustFS bucket/prefix and environment credentials"]
async fn native_http_push_rustfs() {
    exercise(catalogued_server(rustfs_root()).await, "trunk").await;
}

fn rustfs_root() -> StorageRoot {
    let bucket = std::env::var("QUALIFICATION_BUCKET").unwrap();
    let prefix = std::env::var("QUALIFICATION_PREFIX").unwrap();
    assert!(prefix.starts_with("qualification/http-push-"));
    StorageRoot::build(&crate::StorageConfig {
        url: format!("s3://{bucket}/{prefix}"),
        lfs_transfer_origin: None,
        region: None,
        #[cfg(feature = "provider-cdn")]
        cdn: Default::default(),
    })
    .unwrap()
}

async fn rustfs_server() -> Arc<Server> {
    let root = rustfs_root();
    // The SDK test opens the same repository directly through the bucket
    // layout and then checks out those objects through HTTP.
    let layout = StoreLayout::new(root.store.clone(), root.prefix.clone());
    crab_write::capsule_protocol::initialize(
        &layout,
        blake3::hash(root.prefix.as_bytes()).to_hex().as_ref(),
        "refs/heads/main",
    )
    .await
    .unwrap();
    let mut server = fixtures::fixture().await;
    let repo = Arc::get_mut(&mut server)
        .unwrap()
        .repositories
        .get_mut(&("team".into(), "repo".into()))
        .unwrap();
    repo.identity =
        RepositoryIdentity::new(root.provider_namespace, root.prefix.clone(), 1).unwrap();
    repo.config.bucket = root.bucket_label;
    repo.config.prefix = root.prefix;
    repo.store = root.store;
    repo.layout = layout;
    server
}

async fn catalogued_server(root: StorageRoot) -> Arc<Server> {
    let cells = crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    catalogued_server_on(root, cells).await
}

async fn catalogued_server_on(
    root: StorageRoot,
    cells: Arc<crate::cells::runtime::TestRuntime>,
) -> Arc<Server> {
    fixtures::init_test_tracing();
    let catalog = CatalogStore::new(root);
    let record = catalog
        .create_repository(
            "team".into(),
            "repo".into(),
            "team/repo".into(),
            "main".into(),
            String::new(),
            vec![],
        )
        .await
        .unwrap();
    cells
        .client
        .repository(record.id)
        .unwrap()
        .client
        .initialize(record.id)
        .await
        .unwrap();
    let record = catalog.mark_cell_ready(record.id).await.unwrap();
    let repository = crate::repository::catalog::materialize_record(&catalog, &record)
        .await
        .unwrap();
    let mut server = Server::for_test(
        BTreeMap::from([((record.owner, record.name), repository)]).into(),
        catalog.root().store.clone(),
        4,
    );
    server.catalog = Some(catalog);
    server.cells = Some(cells.client.clone());
    server.cell_test_runtime = Some(cells);
    Arc::new(server)
}

async fn exercise(server: Arc<Server>, branch: &str) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    success(
        path,
        &[
            "init",
            &format!("--initial-branch={branch}"),
            "--object-format=sha1",
            ".",
        ],
    )
    .await;
    std::fs::write(path.join("README.md"), "first content\n").unwrap();
    success(path, &["add", "README.md"]).await;
    success(path, &["update-index", "--chmod=+x", "README.md"]).await;
    success(path, &["commit", "-m", "first commit"]).await;
    let first = success(path, &["rev-parse", "HEAD"]).await;
    // A valid Git graph with absent LFS content must fail before artifact upload.
    std::fs::write(
        path.join("missing-lfs"),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 3\n",
            "0".repeat(64)
        ),
    )
    .unwrap();
    success(path, &["add", "missing-lfs"]).await;
    success(path, &["commit", "-m", "missing content dependency"]).await;
    let rejected = git(path, &["push", &url, branch]).await;
    assert!(!rejected.status.success());
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let before = repo.open_view().await.unwrap();
    assert!(before.refs().is_empty());
    assert!(before.capsules().is_empty());
    assert!(
        repo.store
            .list_prefix(&repo.layout.repo_path("packs"))
            .await
            .unwrap()
            .is_empty()
    );
    success(path, &["reset", "--hard", &first]).await;
    success(path, &["tag", "-a", "v1", "-m", "first tag"]).await;
    success(path, &["push", &url, "refs/tags/v1"]).await;
    let response = reqwest::get(format!("http://127.0.0.1:{port}/api/repos/team/repo/refs"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let tag_only: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert!(tag_only["head"].is_null());
    assert_eq!(tag_only["unborn_head"], "refs/heads/main");
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let tag_view = repo.open_view().await.unwrap();
    assert!(!tag_view.capsules().is_empty());
    assert_eq!(tag_view.head(), "refs/heads/main");
    assert!(matches!(
        crab_metadata::manifest_store::read_manifest(&repo.store, &repo.layout).await,
        Err(crab_metadata::error::MetadataError::Storage {
            source: crab_storage::StorageError::NotFound { .. }
        })
    ));
    repo.schedule_maintenance(&server, crate::repository::MaintenanceTrigger::Repair)
        .await
        .unwrap();
    server.finish_maintenance().await.unwrap();
    repo.invalidate().await;
    let indexes = crab_metadata::capsule_protocol::load_browse_indexes(&repo.layout)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        indexes.state_digest(),
        repo.open_view().await.unwrap().state_digest()
    );
    let attribution_url = format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/tree-attribution?rev={first}&limit=100"
    );
    let response = reqwest::get(&attribution_url).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let attribution: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(attribution["state"], "ready");
    assert_eq!(attribution["items"][0]["last_commit"]["oid"], first);

    repo.store
        .delete(&repo.layout.capsule_browse_indexes_path())
        .await
        .unwrap();
    repo.invalidate().await;
    // The browser's first page may wait for the repair this request starts;
    // every other page reports indexing at once.
    let indexing = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/tree-attribution?rev={first}&limit=99"
    ))
    .await
    .unwrap();
    assert_eq!(indexing.status(), StatusCode::ACCEPTED);
    assert_eq!(indexing.headers()[reqwest::header::RETRY_AFTER], "2");
    let indexing: serde_json::Value =
        serde_json::from_slice(&indexing.bytes().await.unwrap()).unwrap();
    assert_eq!(indexing["state"], "indexing");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let response = reqwest::get(&attribution_url).await.unwrap();
            if response.status() == StatusCode::OK {
                let attribution: serde_json::Value =
                    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
                assert_eq!(attribution["state"], "ready");
                assert_eq!(attribution["items"][0]["last_commit"]["oid"], first);
                break;
            }
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }
    })
    .await
    .unwrap();

    for corruption in [
        "missing descriptor",
        "corrupt descriptor",
        "malformed record",
        "oversized record",
    ] {
        // Readiness can precede its repair worker's completion. Drain it before
        // injecting another fault, or that worker can replace the tested record
        // with legitimate graph-only readiness before the corruption probe.
        server.finish_maintenance().await.unwrap();
        let indexes = crab_metadata::capsule_protocol::load_browse_indexes(&repo.layout)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            indexes.state_digest(),
            repo.open_view().await.unwrap().state_digest()
        );
        let path_state_hash = indexes.path_state_hash().unwrap();
        let descriptor = repo
            .layout
            .bulk_manifest_path("path-state", path_state_hash);
        match corruption {
            "missing descriptor" => repo.store.delete(&descriptor).await.unwrap(),
            "corrupt descriptor" => repo
                .store
                .put_overwrite(&descriptor, bytes::Bytes::from_static(b"corrupt"))
                .await
                .unwrap(),
            _ => {
                let size = if corruption == "oversized record" {
                    8192
                } else {
                    1
                };
                repo.store
                    .put_overwrite(
                        &repo.layout.capsule_browse_indexes_path(),
                        bytes::Bytes::from(vec![b'!'; size]),
                    )
                    .await
                    .unwrap();
            }
        }
        repo.invalidate().await;
        let corrupt = reqwest::get(&attribution_url).await.unwrap();
        assert_eq!(
            corrupt.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{corruption}"
        );
        let corrupt: serde_json::Value =
            serde_json::from_slice(&corrupt.bytes().await.unwrap()).unwrap();
        assert_eq!(
            corrupt["error"]["code"], "path_state_corrupt",
            "{corruption}"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let response = reqwest::get(&attribution_url).await.unwrap();
                if response.status() == StatusCode::OK {
                    let attribution: serde_json::Value =
                        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
                    assert_eq!(attribution["items"][0]["last_commit"]["oid"], first);
                    break;
                }
                assert!(matches!(
                    response.status(),
                    StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                ));
            }
        })
        .await
        .unwrap();
    }
    let reader = tempfile::tempdir().unwrap();
    success(
        reader.path(),
        &["-c", "protocol.version=2", "clone", "--bare", &url, "."],
    )
    .await;
    assert_eq!(
        success(reader.path(), &["symbolic-ref", "HEAD"]).await,
        "refs/heads/main"
    );
    assert_eq!(
        success(reader.path(), &["show", "refs/tags/v1:README.md"]).await,
        "first content"
    );
    reader.close().unwrap();
    success(path, &["push", "--atomic", &url, branch, "refs/tags/v1"]).await;
    let archive = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/archive?rev={first}"
    ))
    .await
    .unwrap();
    assert_eq!(archive.status(), StatusCode::OK);
    assert_eq!(
        archive.headers()[reqwest::header::CONTENT_TYPE],
        "application/zip"
    );
    assert_eq!(
        archive.headers()[reqwest::header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"repo-{}.zip\"", &first[..7])
    );
    assert_eq!(archive.headers()["x-crab-commit"], first);
    let archive = archive.bytes().await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(archive)).unwrap();
    assert!(
        archive
            .by_name(&format!("repo-{}/", &first[..7]))
            .unwrap()
            .is_dir()
    );
    let mut readme = String::new();
    archive
        .by_name(&format!("repo-{}/README.md", &first[..7]))
        .unwrap()
        .read_to_string(&mut readme)
        .unwrap();
    assert_eq!(readme, "first content\n");
    std::fs::write(path.join("README.md"), "second content\n").unwrap();
    success(path, &["commit", "-am", "second commit"]).await;
    let second = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["-c", "http.postBuffer=1", "push", &url, branch]).await;
    let rejected = git(
        path,
        &[
            "push",
            "--atomic",
            &url,
            &format!("+{first}:refs/heads/{branch}"),
            "HEAD:refs/heads/rejected",
        ],
    )
    .await;
    assert!(
        !rejected.status.success(),
        "non-fast-forward batch was accepted"
    );
    for extra in [None, Some("HEAD:refs/heads/replacement")] {
        let deletion = format!(":refs/heads/{branch}");
        let mut args = vec!["push", "--atomic", &url, &deletion];
        args.extend(extra);
        let rejected = git(path, &args).await;
        assert!(
            !rejected.status.success(),
            "default branch deletion was accepted"
        );
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("deletion is prohibited"));
    }
    success(path, &["push", &url, "HEAD:refs/heads/temporary"]).await;
    let (deletion, tag) = (":refs/heads/temporary", "HEAD:refs/tags/existing-object");
    success(path, &["push", &url, deletion]).await;
    // A client that lost the reply deletes the ref again, alone or with other updates.
    success(path, &["push", &url, deletion]).await;
    success(path, &["push", &url, deletion, tag]).await;
    success(
        path,
        &["push", &url, ":refs/tags/existing-object", ":refs/tags/v1"],
    )
    .await;

    let response = reqwest::get(format!("http://127.0.0.1:{port}/api/repos/team/repo/refs"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let visible: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(visible["refs"][0]["oid"], second);
    assert_eq!(visible["head"]["name"], format!("refs/heads/{branch}"));
    let readme_path = "524541444d452e6d64";
    let latest = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/commit?rev={second}&path_hex={readme_path}"
    ))
    .await
    .unwrap();
    assert_eq!(latest.status(), StatusCode::OK);
    let latest: serde_json::Value = serde_json::from_slice(&latest.bytes().await.unwrap()).unwrap();
    assert_eq!(latest["oid"], second);
    assert_eq!(latest["message"], "second commit\n");
    assert_eq!(latest["change_kind"], "Modified");
    let path_history = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/commits?rev={second}&path_hex={readme_path}&limit=1"
    ))
    .await
    .unwrap();
    assert_eq!(path_history.status(), StatusCode::OK);
    let path_history: serde_json::Value =
        serde_json::from_slice(&path_history.bytes().await.unwrap()).unwrap();
    assert_eq!(path_history["items"][0]["oid"], second);
    assert_eq!(path_history["items"][0]["change_kind"], "Modified");
    assert_eq!(path_history["items"].as_array().unwrap().len(), 1);
    assert!(path_history["next"].is_string());
    let cursor = path_history["next"].as_str().unwrap();
    let older_history = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/commits?rev={second}&path_hex={readme_path}&limit=1&cursor={cursor}"
    ))
    .await
    .unwrap();
    assert_eq!(older_history.status(), StatusCode::OK);
    let older_history: serde_json::Value =
        serde_json::from_slice(&older_history.bytes().await.unwrap()).unwrap();
    assert_eq!(older_history["items"][0]["oid"], first);
    assert_eq!(older_history["items"][0]["change_kind"], "Added");
    assert!(older_history["next"].is_null());
    let pull_commits = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/commits?rev={second}&base={first}&limit=1"
    ))
    .await
    .unwrap();
    assert_eq!(pull_commits.status(), StatusCode::OK);
    let pull_commits: serde_json::Value =
        serde_json::from_slice(&pull_commits.bytes().await.unwrap()).unwrap();
    assert_eq!(pull_commits["items"][0]["oid"], second);
    assert_eq!(pull_commits["items"].as_array().unwrap().len(), 1);
    assert!(pull_commits["next"].is_null());
    let reader = tempfile::tempdir().unwrap();
    success(reader.path(), &["init", "--bare", "."]).await;
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, branch],
    )
    .await;
    assert_eq!(
        success(reader.path(), &["rev-parse", "FETCH_HEAD"]).await,
        second
    );
    assert_eq!(
        success(reader.path(), &["show", "FETCH_HEAD:README.md"]).await,
        "second content"
    );
    reader.close().unwrap();

    let browser_payload = serde_json::json!({
        "branch": format!("refs/heads/{branch}"),
        "request_id": uuid::Uuid::new_v4(),
        "expected_head": second,
        "path_hex": "646f63732f62726f777365722e747874",
        "content": "created without a checkout\n",
        "message": "Create browser file"
    });
    let manager = crab_lfs::LfsLockManager::lfs(repo.store.clone(), &repo.config.prefix);
    manager
        .lock("docs/browser.txt", "another-subject")
        .await
        .unwrap();
    let locked = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(browser_payload.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::CONFLICT);
    manager.force_unlock("docs/browser.txt").await.unwrap();
    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(browser_payload.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let third = created["commit"].as_str().unwrap().to_owned();
    assert_eq!(created["branch"], format!("refs/heads/{branch}"));
    let stale = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": second,
                "path_hex": "7374616c652e747874",
                "content": "stale\n",
                "message": "Stale commit"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let browser_path = "646f63732f62726f777365722e747874";
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/search?rev={third}&q=browser&limit=10"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let search: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(search["items"].as_array().unwrap().len(), 1);
    assert_eq!(search["items"][0]["path_hex"], browser_path);
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/file?rev={third}&path_hex={browser_path}"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let file: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let created_blob = file["oid"].as_str().unwrap();
    let response = reqwest::Client::new()
        .patch(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": third,
                "expected_blob": created_blob,
                "path_hex": browser_path,
                "content": "edited without a checkout\n",
                "message": "Edit browser file"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let edited: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let fourth = edited["commit"].as_str().unwrap().to_owned();
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/file?rev={fourth}&path_hex={browser_path}"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let file: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(file["text"], "edited without a checkout\n");
    let edited_blob = file["oid"].as_str().unwrap();
    let reader = tempfile::tempdir().unwrap();
    success(reader.path(), &["init", "--bare", "."]).await;
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, branch],
    )
    .await;
    assert_eq!(
        success(reader.path(), &["show", "FETCH_HEAD:docs/browser.txt"]).await,
        "edited without a checkout"
    );
    let stale_file = reqwest::Client::new()
        .delete(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": fourth,
                "expected_blob": created_blob,
                "path_hex": browser_path,
                "message": "Delete stale browser file"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stale_file.status(), StatusCode::CONFLICT);
    let response = reqwest::Client::new()
        .delete(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": fourth,
                "expected_blob": edited_blob,
                "path_hex": browser_path,
                "message": "Delete browser file"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let deleted: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let fifth = deleted["commit"].as_str().unwrap().to_owned();
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/search?rev={fifth}&q=browser&limit=10"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let search: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert!(search["items"].as_array().unwrap().is_empty());
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, branch],
    )
    .await;
    for path in ["FETCH_HEAD:docs/browser.txt", "FETCH_HEAD:docs"] {
        assert!(
            !git(reader.path(), &["cat-file", "-e", path])
                .await
                .status
                .success(),
            "deleted browser path remained visible"
        );
    }

    let binary = [0_u8, 255, 10, 0, 128, 1, 2];
    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/uploads"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": fifth,
                "files": [
                    {
                        "path_hex": "6173736574732f7261772e62696e",
                        "content_base64": base64::engine::general_purpose::STANDARD.encode(binary)
                    },
                    {
                        "path_hex": "646f63732f75706c6f61642e747874",
                        "content_base64": base64::engine::general_purpose::STANDARD.encode("uploaded without a checkout\n")
                    }
                ],
                "message": "Upload browser files"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let uploaded: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let sixth = uploaded["commit"].as_str().unwrap().to_owned();
    assert_eq!(uploaded["paths_hex"].as_array().unwrap().len(), 2);
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, branch],
    )
    .await;
    let raw = git(reader.path(), &["show", "FETCH_HEAD:assets/raw.bin"]).await;
    assert!(raw.status.success());
    assert_eq!(raw.stdout, binary);
    assert_eq!(
        success(reader.path(), &["show", "FETCH_HEAD:docs/upload.txt"]).await,
        "uploaded without a checkout"
    );

    let collision = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/uploads"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": sixth,
                "files": [
                    {"path_hex": "524541444d452e6d64", "content_base64": "Y29sbGlkZQ=="},
                    {"path_hex": "61746f6d69632e747874", "content_base64": "bmV2ZXI="}
                ],
                "message": "Reject an atomic collision"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(collision.status(), StatusCode::CONFLICT);
    let advertised = success(path, &["ls-remote", &url, branch]).await;
    assert_eq!(advertised, format!("{sixth}\trefs/heads/{branch}"));
    assert!(
        !git(reader.path(), &["cat-file", "-e", "FETCH_HEAD:atomic.txt"])
            .await
            .status
            .success()
    );

    let proposal = "browser/proposal";
    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": sixth,
                "new_branch": proposal,
                "path_hex": "70726f706f73616c2e6d64",
                "content": "review this change\n",
                "message": "Propose a browser change"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let proposed: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let proposed_commit = proposed["commit"].as_str().unwrap().to_owned();
    assert_eq!(proposed["branch"], format!("refs/heads/{proposal}"));
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, proposal],
    )
    .await;
    assert_eq!(
        success(reader.path(), &["rev-parse", "FETCH_HEAD"]).await,
        proposed_commit
    );
    assert_eq!(
        success(reader.path(), &["show", "FETCH_HEAD:proposal.md"]).await,
        "review this change"
    );
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, branch],
    )
    .await;
    assert_eq!(
        success(reader.path(), &["rev-parse", "FETCH_HEAD"]).await,
        sixth
    );
    assert!(
        !git(reader.path(), &["cat-file", "-e", "FETCH_HEAD:proposal.md"])
            .await
            .status
            .success(),
        "proposal changed the source branch"
    );
    let duplicate = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": sixth,
                "new_branch": proposal,
                "path_hex": "6e657665722e747874",
                "content": "never published\n",
                "message": "Reject duplicate proposal branch"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    assert_eq!(
        success(reader.path(), &["ls-remote", &url, proposal]).await,
        format!("{proposed_commit}\trefs/heads/{proposal}")
    );
    let upload_proposal = "browser/upload-proposal";
    let proposal_binary = [7_u8, 0, 255, 42];
    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/uploads"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": format!("refs/heads/{branch}"),
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": sixth,
                "new_branch": upload_proposal,
                "files": [{
                    "path_hex": "70726f706f73616c2e62696e",
                    "content_base64": base64::engine::general_purpose::STANDARD.encode(proposal_binary)
                }],
                "message": "Propose a browser upload"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let proposed_upload: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let proposed_upload_commit = proposed_upload["commit"].as_str().unwrap().to_owned();
    assert_eq!(
        proposed_upload["branch"],
        format!("refs/heads/{upload_proposal}")
    );
    success(
        reader.path(),
        &["-c", "protocol.version=2", "fetch", &url, upload_proposal],
    )
    .await;
    let raw = git(reader.path(), &["show", "FETCH_HEAD:proposal.bin"]).await;
    assert!(raw.status.success());
    assert_eq!(raw.stdout, proposal_binary);
    reader.close().unwrap();

    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let remote = repo
        .open_current(&server, server.options, &server.cancellation)
        .await
        .unwrap();
    let refs: BTreeMap<_, _> = remote
        .refs()
        .entries
        .iter()
        .map(|entry| (entry.name.clone(), entry.target.to_string()))
        .collect();
    assert_eq!(
        refs,
        BTreeMap::from([
            (format!("refs/heads/{branch}"), sixth),
            (format!("refs/heads/{proposal}"), proposed_commit),
            (
                format!("refs/heads/{upload_proposal}"),
                proposed_upload_commit,
            ),
        ])
    );
    let listing = success(path, &["rev-list", "--objects", "HEAD"]).await;
    let mut expected = Vec::new();
    for line in listing.lines() {
        let oid = line.split_whitespace().next().unwrap();
        let kind = success(path, &["cat-file", "-t", oid]).await;
        let output = git(path, &["cat-file", &kind, oid]).await;
        assert!(output.status.success());
        expected.push((
            gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap(),
            output.stdout,
        ));
    }
    // The reader must not depend on a surviving client clone or object database.
    directory.close().unwrap();
    let operation = remote
        .operation(
            crab_remote_git::OperationKind::Repository,
            &server.cancellation,
        )
        .await
        .unwrap();
    for (oid, expected) in expected {
        let actual = operation.read_object(oid).await.unwrap();
        assert_eq!(actual.data.as_ref(), expected);
    }
    operation.finish(Ok(())).await.unwrap();
    let reference = format!("refs/heads/{branch}");
    let base = remote
        .refs()
        .entries
        .iter()
        .find(|entry| entry.name == reference)
        .unwrap()
        .target;
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/api/repos/team/repo/file?rev={base}&path_hex=524541444d452e6d64"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let file: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let response = reqwest::Client::new()
        .patch(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/contents"
        ))
        .header("content-type", "application/json")
        .header("x-crab-repository-id", repo.id.to_string())
        .body(
            serde_json::json!({
                "branch": reference,
                "request_id": uuid::Uuid::new_v4(),
                "expected_head": base.to_string(),
                "expected_blob": file["oid"],
                "new_branch": "mode-proof",
                "path_hex": "524541444d452e6d64",
                "content": "executable after browser editing\n",
                "message": "Preserve executable mode"
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mode_reader = tempfile::tempdir().unwrap();
    success(mode_reader.path(), &["init", "--bare", "."]).await;
    success(mode_reader.path(), &["fetch", &url, "mode-proof"]).await;
    let mode = success(mode_reader.path(), &["ls-tree", "FETCH_HEAD", "README.md"]).await;
    assert!(mode.starts_with("100755 blob "), "{mode}");
    assert_eq!(
        success(mode_reader.path(), &["show", "FETCH_HEAD:README.md"]).await,
        "executable after browser editing"
    );
    server.cancellation.cancel();
    stop.cancel();
    http.await.unwrap();
    server.receives.close();
    server.receives.wait().await;
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn git_publication_batch_is_invisible_until_the_shared_commit() {
    exercise_group(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn git_publication_batch_recovers_a_whole_decision_after_owner_loss() {
    exercise_group(true).await;
}

async fn exercise_group(recover: bool) {
    use crate::cells::directory::IdentityKey;
    use crate::cells::repository::{git_publication as cell, push_attribution, recent_pushes};
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use crab_write::capsule_protocol::{open_root, prepare_publication};
    use uuid::Uuid;

    let (store, hold) = hold_activation_commit();
    let mut server = catalogued_server(StorageRoot::memory(store, "batch")).await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let client = server.cells().unwrap();
    let proof = client.repository_owner(repo.id).await.unwrap();
    let epoch = proof.epoch;
    Arc::get_mut(&mut server)
        .unwrap()
        .route_test_repository_owners(proof.node);
    let cancel = CancellationToken::new();
    let base = open_root(&repo.layout).await.unwrap();
    let mut decisions = Vec::new();
    let mut plans = Vec::new();
    let mut prepared_moves = Vec::new();
    for i in 1..=5 {
        let branch = format!("refs/heads/topic-{i}");
        let old = format!("{:040x}", i + 10);
        let initial = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                branch.clone(),
                None,
                Some(old.clone()),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&initial, Vec::new(), Vec::new()).unwrap();
        crab_write::capsule_protocol::publish(&repo.layout, base.clone(), &initial, capsule)
            .await
            .unwrap();
        let edit = CapsuleRefEdit::new(branch, Some(old), Some(format!("{i:040x}")), None);
        let plan = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
        let transaction =
            CapsuleTransaction::for_plan_attempt(base.record().digest(), &plan, vec![edit])
                .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        let prepared = prepare_publication(&repo.layout, base.clone(), &transaction, capsule)
            .await
            .unwrap();
        decisions.push(cell::Decision {
            policy: Some(cell::PolicyVersion {
                protections: 0,
                rulesets: 0,
            }),
            attempt: Uuid::now_v7(),
            epoch,
            placement: repo.identity.placement_generation(),
            update: cell::Update::Capsule(prepared.coordinated_publication().unwrap()),
            materialized: false,
            push: None,
            kept: BTreeMap::new(),
            billing_owner: None,
            billing_acknowledged_at_ms: None,
            billing_sequence: None,
            billing_activation: None,
        });
        plans.push((plan, transaction));
        prepared_moves.push(prepared);
    }
    let actor = IdentityKey {
        issuer: "fixture".into(),
        subject: "writer".into(),
    };
    let version = |index: usize| push_attribution::RefVersion {
        epoch: base.record().root().ref_epoch().to_owned(),
        transaction: plans[index].1.id().unwrap(),
    };
    let member = |index: usize| {
        let reference = format!("refs/heads/topic-{}", index + 1);
        let edit = &plans[index].1.edits()[0];
        cell::Member {
            hints: cell::Hints {
                recent: Some(recent_pushes::RecordInput {
                    actor: actor.clone(),
                    intent: recent_pushes::Intent {
                        plan: plans[index].0.clone(),
                        branches: vec![recent_pushes::Branch {
                            name: reference.clone(),
                            oid: edit.new_oid().unwrap().to_owned(),
                        }],
                        transaction: None,
                    },
                }),
                attribution: Some(push_attribution::Attribution {
                    publication: version(index),
                    authority: None,
                    actor: [7; 32],
                    predecessors: BTreeMap::from([(reference.clone(), None)]),
                }),
            },
            transaction: plans[index].1.clone(),
            decision: decisions[index].clone(),
            observed: Default::default(),
        }
    };
    let recent = async || {
        client
            .query::<recent_pushes::List>(repo.id, None, actor.clone())
            .await
            .unwrap()
            .output
    };
    let pins = async || {
        crab_coordination::PublicationPin::displaced(
            repo.store.inner(),
            repo.layout.global_prefix(),
            repo.id,
            epoch + 1,
        )
        .await
        .unwrap()
    };
    let pending = async || {
        client
            .query::<cell::GetPending>(repo.id, None, ())
            .await
            .unwrap()
            .output
            .pending
    };
    let mut stale = vec![member(0), member(1)];
    stale[0].decision.policy = Some(cell::PolicyVersion {
        protections: 1,
        rulesets: 0,
    });
    assert!(
        !client
            .command::<cell::DecideBatch>(
                repo.id,
                crate::app::mutation_identity().unwrap(),
                (None, stale)
            )
            .await
            .unwrap()
            .output
    );
    assert!(recent().await.is_empty());
    let mut mismatched = member(0);
    mismatched.hints.attribution.as_mut().unwrap().publication = version(1);
    assert!(
        client
            .command::<cell::DecideBatch>(
                repo.id,
                crate::app::mutation_identity().unwrap(),
                (None, vec![mismatched])
            )
            .await
            .is_err()
    );
    assert!(pending().await.is_empty());
    if recover {
        assert!(
            client
                .command::<cell::DecideBatch>(
                    repo.id,
                    crate::app::mutation_identity().unwrap(),
                    (None, (0..3).map(member).collect())
                )
                .await
                .unwrap()
                .output
        );
        let group = pending().await;
        let id = group[1].attempt;
        for (attempts, retired) in [
            (vec![id], None),
            (
                group.iter().map(|m| m.attempt).collect(),
                Some(Uuid::now_v7()),
            ),
        ] {
            assert!(
                client
                    .command::<cell::Finish>(
                        repo.id,
                        crate::app::mutation_identity().unwrap(),
                        cell::Completion::Published { attempts, retired }
                    )
                    .await
                    .is_err()
            );
            assert_eq!(pending().await, group);
        }
        for completion in [
            cell::Completion::Materialized(id),
            cell::Completion::PinsRetired(id),
            cell::Completion::GroupMaterialized(vec![id]),
            cell::Completion::GroupPinsRetired(group.iter().map(|m| m.attempt).collect()),
        ] {
            client
                .command::<cell::Finish>(
                    repo.id,
                    crate::app::mutation_identity().unwrap(),
                    completion,
                )
                .await
                .unwrap();
        }
        assert_eq!(pending().await, group);
        assert!(
            client
                .query::<cell::BillingPosition>(repo.id, None, ())
                .await
                .unwrap()
                .output
                .is_none()
        );
        assert!(
            !client
                .command::<cell::DecideBatch>(
                    repo.id,
                    crate::app::mutation_identity().unwrap(),
                    (None, (1..4).map(member).collect())
                )
                .await
                .unwrap()
                .output
        );
        super::fence::recover(&server, &repo, &cancel)
            .await
            .unwrap();
    } else {
        let leases = crab_remote::publication::acquire_leases(
            &repo.store,
            &repo.layout,
            ["refs/heads/topic-1".to_owned()],
            crab_remote::publication::LeaseOptions::renewing(super::publish::TTL),
            &cancel,
        )
        .await
        .unwrap();
        let writers = &leases.gc_writers();
        let submit = |candidate: Option<(
            cell::Member,
            crab_write::capsule_protocol::PreparedCapsulePublication,
        )>,
                      lose_lease: bool,
                      pusher: Option<Principal>| {
            repo.git_batches.prepare().run(
                &server,
                &repo,
                &cancel,
                move |ticket, _, scope| async move {
                    let (candidate, prepared) = candidate.ok_or(super::ReceiveError::Locked)?;
                    if lose_lease {
                        scope.cancel();
                    }
                    let writers = writers.clone();
                    Ok(ticket.submit(candidate, prepared, writers, pusher).await?)
                },
            )
        };
        let mut moves = prepared_moves.into_iter().map(Some).collect::<Vec<_>>();
        let mut proposal = |i: usize| Some((member(i), moves[i].take().unwrap()));
        let turn = repo.git_publication.lock().await;
        hold.arm();
        let (revoked, first, denied, second, third, cancelled, (), ()) = tokio::join!(
            biased;
            // This one names the shared pin before its access is checked again.
            submit(proposal(4), false, Some(Principal::anonymous())),
            submit(proposal(0), false, None),
            submit(None, false, None),
            submit(proposal(1), false, None),
            submit(proposal(2), false, None),
            submit(proposal(3), true, None),
            async { drop(turn) },
            async {
                hold.reached().await;
                let accepted = pending().await;
                assert_eq!(accepted.len(), 3);
                let protected = pins().await;
                assert_eq!(protected.len(), 1);
                assert_eq!(protected[0].attempt, accepted[0].attempt);
                let view = repo.open_ref_view().await.unwrap();
                for i in 1..=4 {
                    assert_eq!(view.refs().get(&format!("refs/heads/topic-{i}")), Some(&format!("{:040x}", i+10)));
                }
                hold.resume();
            },
        );
        assert!(first.unwrap() && second.unwrap() && third.unwrap());
        assert!(matches!(
            revoked,
            Err(super::ReceiveError::Write(crab_write::WriteError::PublicationAuthority(error)))
                if error.is::<super::ReceiveError>()
        ));
        assert!(matches!(denied, Err(super::ReceiveError::Locked)));
        assert!(!cancelled.unwrap());
        leases.release().await;
    }
    assert!(pending().await.is_empty());
    super::fence::recover(&server, &repo, &cancel)
        .await
        .unwrap();
    assert!(pins().await.is_empty());
    let recorded = recent().await;
    assert_eq!(recorded.len(), 3);
    for (i, (plan, _)) in plans.iter().enumerate() {
        assert_eq!(recorded.iter().any(|intent| intent.plan == *plan), i < 3);
        let latest = client
            .query::<push_attribution::Latest>(
                repo.id,
                None,
                push_attribution::LatestInput {
                    reference: format!("refs/heads/topic-{}", i + 1),
                    visible: version(i),
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(latest, (i < 3).then_some([7; 32]));
    }
    let mut activations = std::collections::BTreeSet::new();
    for (plan, transaction) in plans.iter().take(3) {
        let receipt = crab_metadata::capsule_protocol::read_capsule_plan_receipt(
            &repo.store,
            &repo.layout,
            plan,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(receipt.transaction(), transaction);
        activations.insert(receipt.committed_activation_id().to_owned());
    }
    assert_eq!(activations.len(), 1);
    let admission = client
        .query::<cell::Admit>(repo.id, None, ())
        .await
        .unwrap()
        .output;
    assert!(!admission.pending);
    if !recover {
        // Lose the in-memory confirmation and replay the storage state
        // just after Cell completion, before either delete succeeded.
        let cleanup = admission.cleanup.unwrap();
        let pin = crab_coordination::PublicationPin {
            repository: repo.id,
            epoch: cleanup.epoch,
            attempt: cleanup.attempt,
        };
        assert_eq!(*repo.retired_git_pin.borrow(), Some(pin.attempt));
        repo.retired_git_pin.send_replace(None);
        pin.protect(
            repo.store.inner(),
            repo.layout.global_prefix(),
            repo.layout.repo_prefix(),
        )
        .await
        .unwrap();
        super::fence::recover_on_owner(&server, &repo, &cancel)
            .await
            .unwrap();
        assert!(pins().await.is_empty());
        assert_eq!(*repo.retired_git_pin.borrow(), Some(pin.attempt));
        assert_eq!(
            admission.recent,
            activations.iter().cloned().collect::<Vec<_>>()
        );
    }
    assert_eq!(
        repo.ref_oid("refs/heads/topic-4").await.unwrap(),
        Some(format!("{:040x}", 14))
    );
    for i in 1..=3 {
        assert_eq!(
            repo.ref_oid(&format!("refs/heads/topic-{i}"))
                .await
                .unwrap(),
            Some(format!("{i:040x}"))
        );
    }
    let refused = async |second| {
        let request = crate::app::mutation_identity().unwrap();
        let members = vec![member(0), second];
        let decided = client.command::<cell::DecideBatch>(repo.id, request, (None, members));
        decided.await.is_err()
    };
    // Isolate each violation from the others, including when there are no hints.
    for (plan, edit, mismatched_id) in [(1, 0, false), (0, 1, false), (2, 1, true)] {
        let mut second = member(1);
        second.hints = Default::default();
        second.transaction = CapsuleTransaction::for_plan_attempt(
            base.record().digest(),
            &plans[plan].0,
            plans[edit].1.edits().to_vec(),
        )
        .unwrap();
        if !mismatched_id && let cell::Update::Capsule(capsule) = &mut second.decision.update {
            capsule.transaction_id = second.transaction.id().unwrap();
        }
        assert!(refused(second).await);
    }
    // The events that rely on a kept tip have to learn about its root.
    let mut keeping = member(1);
    keeping.hints = Default::default();
    let root = crate::cells::repository::actions::lines::Root {
        repository: repo.id,
        name: crate::git::actions_root(Uuid::now_v7(), crate::git::ACTIONS_PREVIOUS),
        commit: format!("{:040x}", 12),
    };
    keeping.decision.kept = [("refs/heads/topic-2".into(), root)].into();
    assert!(refused(keeping).await);
    // An event has to name the branch and the commit of its own transaction.
    for (branch, commit) in [(3, 2), (2, 3)] {
        use crate::cells::repository::actions::{Binding, push};
        let mut second = member(1);
        second.hints = Default::default();
        second.decision.push = Some(Box::new(push::Push {
            binding: Binding {
                repository: repo.id,
                owner_epoch: repo.ownership_epoch,
                actor: actor.clone(),
                submission: Uuid::now_v7(),
                fingerprint: push::digest([]),
            },
            origin: push::Origin {
                plan: plans[1].0.clone(),
                previous: Some(format!("{:040x}", 12)),
                comparison: None,
            },
            reference: format!("refs/heads/topic-{branch}"),
            commit: format!("{commit:040x}"),
            tag_oid: None,
            workflows: Default::default(),
            refusable: false,
        }));
        assert!(refused(second).await);
    }
    assert!(pending().await.is_empty());
    fixtures::close(&server).await;
}
