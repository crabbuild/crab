use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::HttpBody as _;
use futures_util::StreamExt as _;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

use crate::local_disk::{DiskBudget, LocalStaging};
use crate::server::http::router;
use crate::tests::git::{git, success};
use crate::tests::server as fixtures;
use crate::transfer_admission::{GIT_WAIT, INTERACTIVE_WAIT};

#[tokio::test(flavor = "multi_thread")]
async fn git_negotiates_a_common_ancestor_before_pushing_a_diverged_branch() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let commits = linear_history(path).await;
    success(path, &["push", &url, "main"]).await;
    success(path, &["switch", "-c", "topic", &commits[1]]).await;
    success(path, &["commit", "--allow-empty", "-m", "topic"]).await;
    let common = success(
        path,
        &[
            "-c",
            "protocol.version=2",
            "fetch",
            "--negotiate-only",
            "--negotiation-tip=HEAD",
            &url,
        ],
    )
    .await;
    assert!(common.lines().any(|oid| oid == commits[1]));
    success(path, &["-c", "push.negotiate=true", "push", &url, "topic"]).await;
    let clone = tempfile::tempdir().unwrap();
    success(clone.path(), &["clone", &url, "."]).await;
    assert_eq!(
        success(clone.path(), &["rev-parse", "origin/topic"]).await,
        success(path, &["rev-parse", "HEAD"]).await
    );
    success(clone.path(), &["fsck", "--strict"]).await;
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_stays_bounded_and_available_while_transfers_are_full() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let commits = linear_history(path).await;
    success(path, &["push", &url, "main"]).await;
    let client = tempfile::tempdir().unwrap();
    let mut held = Vec::new();
    for _ in 0..server.transfer_admission.local_capacity() {
        held.push(
            server
                .transfer_admission
                .wait_for_capacity(GIT_WAIT, &server.cancellation)
                .await
                .unwrap(),
        );
    }
    let refs = success(
        path,
        &["-c", "protocol.version=2", "ls-remote", "--symref", &url],
    )
    .await;
    assert!(refs.contains("ref: refs/heads/main\tHEAD"));
    assert!(refs.contains(&format!("{}\trefs/heads/main", commits[2])));
    success(path, &["push", "--dry-run", &url, "main"]).await;
    // Git reports a refusal at once, so its requests outwait those of a browser.
    let patience = INTERACTIVE_WAIT + Duration::from_millis(500);
    let clone = async { success(client.path(), &["clone", &url, "."]).await };
    tokio::pin!(clone);
    assert!(tokio::time::timeout(patience, &mut clone).await.is_err());
    let permits = server
        .git_discovery
        .try_acquire_many(server.git_discovery.available_permits() as u32)
        .unwrap();
    let discovery = async { success(path, &["ls-remote", &url]).await };
    tokio::pin!(discovery);
    assert!(
        tokio::time::timeout(patience, &mut discovery)
            .await
            .is_err()
    );
    drop(permits);
    assert!(discovery.await.contains("refs/heads/main"));
    for permit in held {
        permit.release().await;
    }
    clone.await;
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn unfinished_requests_do_not_keep_others_from_listing_refs() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    linear_history(path).await;
    success(path, &["push", &url, "main"]).await;
    let slots = server.git_discovery.available_permits();
    let mut unfinished = Vec::new();
    for sent in [0, super::SMALL_BODY_BYTES + 1] {
        for _ in 0..=slots {
            let sent = axum::body::Bytes::from(vec![b'0'; sent]);
            let sent = futures_util::stream::iter([Ok::<_, std::io::Error>(sent)]);
            let body = sent.chain(futures_util::stream::pending());
            let request = upload_pack(axum::body::Body::from_stream(body));
            unfinished.push(tokio::spawn(router(Arc::clone(&server)).oneshot(request)));
        }
    }
    eventually(|| server.git_bodies.available_permits() == 0).await;
    let refs = success(path, &["ls-remote", &url, "refs/heads/main"]).await;
    assert!(refs.ends_with("refs/heads/main"), "{refs}");
    for request in unfinished {
        request.abort();
    }
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// The length of a reply is known only if all of it is there when it starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_pack_is_a_stream_only_without_memory_for_it() {
    let server = fixtures::fixture().await;
    let tip = small_history(&server).await;
    let room = server.replies.fill();
    let streamed = fetch(&server, &tip).await;
    drop(room);
    let whole = fetch(&server, &tip).await;
    let lengths = [&streamed, &whole].map(|body| body.size_hint().exact());
    let whole = axum::body::to_bytes(whole, usize::MAX).await.unwrap();
    assert_eq!(lengths, [None, Some(whole.len() as u64)]);
    let streamed = axum::body::to_bytes(streamed, usize::MAX).await.unwrap();
    assert_eq!(streamed, whole);
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_reply_takes_up_memory_until_its_client_has_it() {
    let server = fixtures::fixture().await;
    let tip = small_history(&server).await;
    let left = || server.replies.fill().num_permits();
    let capacity = left();
    let unread = fetch(&server, &tip).await;
    assert!(left() < capacity);
    drop(unread);
    assert_eq!(left(), capacity);
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_download_frees_its_slot_and_is_charged_to_local_disk() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let slots = server.transfer_admission.local_capacity();
    let disk = server.local_staging.available_bytes();
    let mut unread = Vec::new();
    for _ in 0..=slots {
        unread.push(fetch(&server, &tip).await);
    }
    eventually(|| server.transfer_admission.available_permits() == slots).await;
    assert!(server.local_staging.available_bytes() < disk - (slots * LARGE) as u64);
    for body in unread {
        let pack = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        assert!(pack.len() > LARGE && pack.ends_with(b"0000"));
    }
    eventually(|| server.local_staging.available_bytes() == disk).await;
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_waits_for_local_disk_while_pushes_go_on() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    success(source.path(), &["clone", &url, "."]).await;
    let space: &dyn crab_remote_git::PackSpace = &server.local_staging;
    eventually(|| {
        server.clones.drop_oldest();
        space.try_acquire(space.capacity())
    })
    .await;

    let mut body = fetch(&server, &tip).await.into_data_stream();
    let commit = &["commit", "--allow-empty", "-m", "during the wait"];
    success(source.path(), commit).await;
    success(source.path(), &["push", &url, "main"]).await;
    let mut received = Vec::new();
    while let Ok(Some(bytes)) = tokio::time::timeout(QUIET, body.next()).await {
        received.extend(bytes.unwrap());
    }
    assert!(!received.windows(4).any(|bytes| bytes == b"PACK"));

    space.release(space.capacity());
    while let Some(bytes) = body.next().await {
        received.extend(bytes.unwrap());
    }
    assert!(received.len() > LARGE && received.ends_with(b"0000"));
    drop(body);
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// Git cuts a shallow client's walk only at its own boundaries, so a merge of
/// a branch that forked behind the boundary carries that branch's history.
#[tokio::test(flavor = "multi_thread")]
async fn shallow_clone_fetch_follows_merges_past_its_boundary() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let commits = linear_history(path).await;
    success(path, &["push", &url, "main"]).await;
    let client = tempfile::tempdir().unwrap();
    success(
        client.path(),
        &[
            "-c",
            "protocol.version=2",
            "clone",
            "--depth=1",
            "--branch",
            "main",
            &url,
            ".",
        ],
    )
    .await;

    import_long_side_history(path, &commits[0]);
    let side = success(path, &["rev-parse", "side"]).await;
    success(path, &["merge", "--no-ff", "-m", "merge side", "side"]).await;
    let merge = success(path, &["rev-parse", "HEAD"]).await;
    success(path, &["push", &url, "main"]).await;

    success(
        client.path(),
        &["-c", "protocol.version=2", "fetch", "origin", "main"],
    )
    .await;
    for (object, expected) in [
        (&merge, true),
        (&side, true),
        (&commits[0], true),
        (&commits[1], false),
    ] {
        let present = git(client.path(), &["cat-file", "-e", object])
            .await
            .status
            .success();
        assert_eq!(present, expected, "{object}");
    }
    assert_eq!(
        std::fs::read_to_string(client.path().join(".git/shallow")).unwrap(),
        format!("{}\n", commits[2])
    );
    success(client.path(), &["fsck", "--connectivity-only"]).await;

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// Depth and filtered clones whose walk outruns the native producer's budget
/// get exactly the boundary and objects of Git's own clone. The depth
/// boundary is known only once the pack is generated.
#[tokio::test(flavor = "multi_thread")]
async fn native_depth_and_filter_clones_match_git() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let commits = linear_history(path).await;
    success(path, &["config", "uploadpack.allowFilter", "true"]).await;
    import_long_side_history(path, &commits[0]);
    success(path, &["merge", "--no-ff", "-m", "merge side", "side"]).await;
    success(path, &["push", &url, "main"]).await;
    let source_url = format!("file://{}", path.display());

    for options in [
        &["--depth=1050"][..],
        &["--filter=blob:none"],
        &["--depth=1050", "--filter=blob:none"],
    ] {
        let mut clones = Vec::new();
        for remote in [&url, &source_url] {
            let clone = tempfile::tempdir().unwrap();
            let mut args = vec![
                "-c",
                "protocol.version=2",
                "clone",
                "--bare",
                "--no-tags",
                "--single-branch",
                "--branch=main",
            ];
            args.extend(options);
            args.extend([remote.as_str(), "."]);
            success(clone.path(), &args).await;
            let shallow = std::fs::read_to_string(clone.path().join("shallow")).unwrap_or_default();
            let objects = success(
                clone.path(),
                &[
                    "cat-file",
                    "--batch-all-objects",
                    "--batch-check=%(objectname)",
                ],
            )
            .await;
            clones.push((shallow, objects));
        }
        assert_eq!(clones[0], clones[1], "{options:?}");
    }

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// Native Git needs local disk for the packs and a response at once. A long request must
/// not depend on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_fetch_does_not_need_local_disk_for_every_pack() {
    let mut server = fixtures::fixture().await;
    let disk = tempfile::tempdir().unwrap();
    // Three quarters of this hold any response, but not the packs beside it.
    let budget = DiskBudget::new(2 * LARGE as u64);
    let disk = LocalStaging::new(disk.path().join("responses"), budget, 0).unwrap();
    let disk = Arc::new(disk.with_clones(&server.clones));
    let runtime = crab_remote_git::RemoteGitRuntime::default().with_pack_space(disk);
    Arc::get_mut(&mut server).unwrap().runtime = Arc::new(runtime);
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let commits = linear_history(path).await;
    commit_large_file(path).await;
    success(path, &["push", &url, "main"]).await;
    // This client has a commit that no branch of the server ever pointed to.
    success(path, &["branch", "old", &commits[1]]).await;
    let source_url = format!("file://{}", path.display());
    let client = tempfile::tempdir().unwrap();
    let old = &["clone", "--branch=old", "--single-branch", &source_url, "."];
    success(client.path(), old).await;

    import_long_side_history(path, &commits[0]);
    success(path, &["merge", "--no-ff", "-m", "merge side", "side"]).await;
    success(path, &["push", &url, "main"]).await;
    success(client.path(), &["fetch", &url, "main"]).await;
    let clone = tempfile::tempdir().unwrap();
    success(clone.path(), &["clone", "--depth=1050", &url, "."]).await;
    let merge = success(path, &["rev-parse", "HEAD"]).await;
    for (repository, tip) in [(&client, "FETCH_HEAD"), (&clone, "HEAD")] {
        assert_eq!(success(repository.path(), &["rev-parse", tip]).await, merge);
        success(repository.path(), &["fsck", "--strict", tip]).await;
    }
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// More than a reply holds in memory for a client that has stopped reading.
pub(super) const LARGE: usize = super::replies::SMALL as usize + (1 << 20);
/// Enough for a reply that waits for nothing to send what it has.
const QUIET: Duration = Duration::from_millis(200);

pub(super) async fn large_history(server: &Arc<crate::server::Server>) -> String {
    pushed_history(server, true).await
}

async fn small_history(server: &Arc<crate::server::Server>) -> String {
    pushed_history(server, false).await
}

async fn pushed_history(server: &Arc<crate::server::Server>, is_large: bool) -> String {
    let (url, stop, http) = serve(server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    linear_history(path).await;
    if is_large {
        commit_large_file(path).await;
    }
    success(path, &["push", &url, "main"]).await;
    eventually(|| server.receives.is_empty()).await;
    stop.cancel();
    http.await.unwrap();
    success(path, &["rev-parse", "HEAD"]).await
}

async fn commit_large_file(path: &Path) {
    let mut incompressible = vec![0; LARGE];
    blake3::Hasher::new()
        .finalize_xof()
        .fill(&mut incompressible);
    std::fs::write(path.join("large.bin"), incompressible).unwrap();
    success(path, &["add", "large.bin"]).await;
    success(path, &["commit", "-m", "large"]).await;
}

/// Ask for the history of `tip` without reading the reply. The client names a commit
/// that the server does not know, so it gets a pack of its own.
async fn fetch(server: &Arc<crate::server::Server>, tip: &str) -> axum::body::Body {
    let own = "1".repeat(40);
    let request = upload_pack(axum::body::Body::from(format!(
        "0012command=fetch\n00010032want {tip}\n0032have {own}\n0009done\n0000"
    )));
    let response = router(Arc::clone(server)).oneshot(request).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    response.into_body()
}

pub(super) fn upload_pack(body: axum::body::Body) -> axum::extract::Request {
    axum::http::Request::builder()
        .method("POST")
        .uri("/git/team/repo.git/git-upload-pack")
        .header("host", "localhost:8788")
        .header("content-type", "application/x-git-upload-pack-request")
        .header("git-protocol", "version=2")
        .body(body)
        .unwrap()
}

pub(super) async fn eventually(condition: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

pub(super) async fn serve(
    server: &Arc<crate::server::Server>,
) -> (String, CancellationToken, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    (
        format!("http://127.0.0.1:{port}/git/team/repo.git"),
        stop,
        http,
    )
}

/// Commit three generations of one file on `main`.
async fn linear_history(path: &Path) -> Vec<String> {
    success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let mut commits = Vec::new();
    for generation in 1..=3 {
        std::fs::write(
            path.join("history.txt"),
            format!("generation {generation}\n"),
        )
        .unwrap();
        success(path, &["add", "history.txt"]).await;
        success(path, &["commit", "-m", &format!("generation {generation}")]).await;
        commits.push(success(path, &["rev-parse", "HEAD"]).await);
    }
    commits
}

/// Fork `side` at `from` with 1,101 commits. A clone with a depth or a filter leaves more
/// than 1,024 of them to native Git.
fn import_long_side_history(path: &Path, from: &str) {
    let commit = "commit refs/heads/side\ncommitter Crab Test <crab@example.invalid> 1 +0000\ndata 4\nside\n";
    let mut side_history =
        format!("{commit}from {from}\nM 100644 inline side.txt\ndata 5\nside\n\n");
    side_history.push_str(&format!("{commit}\n").repeat(1_100));
    let mut import = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    import
        .stdin
        .take()
        .unwrap()
        .write_all(side_history.as_bytes())
        .unwrap();
    assert!(import.wait().unwrap().success());
}
