use std::sync::Arc;

use axum::{
    body::{Body, BodyDataStream, to_bytes},
    http::StatusCode,
    response::Response,
};
use crab_remote_git::PackSpace as _;
use crab_storage::Store;
use futures_util::{StreamExt as _, future::join_all};
use object_store::path::Path;
use tower::ServiceExt as _;

use super::*;
use crate::{
    git::{
        SILENCE,
        receive::ActionSource,
        shallow_fetch_tests::{LARGE, eventually, large_history, serve, upload_pack},
    },
    server::{Server, http::router},
    tests::{git::success, requests::Requests, server as fixtures},
};

/// Packet of Git clients, which asks for a reply that is multiplexed throughout.
const SIDEBAND_ALL: &str = "0011sideband-all\n";

/// Ask for the history of `tip` as Git clients do. `depth` is a packet, or nothing for
/// all history.
async fn clone(server: &Arc<Server>, tip: &str, depth: &str) -> Response {
    plain_clone(server, tip, &format!("{SIDEBAND_ALL}{depth}")).await
}

/// Ask as go-git does, whose reply only multiplexes the pack.
async fn plain_clone(server: &Arc<Server>, tip: &str, depth: &str) -> Response {
    let request = format!("0012command=fetch\n0001{depth}0032want {tip}\n0009done\n0000");
    let request = upload_pack(Body::from(request));
    router(Arc::clone(server)).oneshot(request).await.unwrap()
}

/// Read a whole reply and return its pack.
async fn pack(reply: Response) -> Vec<u8> {
    assert_eq!(reply.status(), StatusCode::OK);
    pack_in(&to_bytes(reply.into_body(), usize::MAX).await.unwrap())
}

fn pack_in(reply: &[u8]) -> Vec<u8> {
    let failure = channel(reply, 3);
    assert!(failure.is_empty(), "{}", String::from_utf8_lossy(&failure));
    let mut data = channel(reply, 1);
    let header = data.windows(4).position(|bytes| bytes == b"PACK").unwrap();
    data.split_off(header)
}

/// What the packets of one sideband channel carry together.
fn channel(mut reply: &[u8], number: u8) -> Vec<u8> {
    let mut data = Vec::new();
    while !reply.is_empty() {
        let length = std::str::from_utf8(&reply[..4]).unwrap();
        let length = usize::from_str_radix(length, 16).unwrap().max(4);
        let (packet, rest) = reply.split_at(length);
        if packet.get(4) == Some(&number) {
            data.extend(&packet[5..]);
        }
        reply = rest;
    }
    data
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_clones_share_one_pack() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let disk = server.local_staging.available_bytes();
    for (round, kind) in [SIDEBAND_ALL, ""].into_iter().enumerate() {
        let replies = join_all((0..16).map(|_| plain_clone(&server, &tip, kind))).await;
        let packs = join_all(replies.into_iter().map(pack)).await;
        let first = &packs[0];
        assert!(first.len() > LARGE);
        assert!(packs.iter().all(|pack| pack == first));

        // One file served them all, and stays for the next one.
        let shared = first.len() as u64;
        assert_eq!(server.local_staging.available_bytes(), disk - shared);
        assert_eq!(&pack(plain_clone(&server, &tip, kind).await).await, first);
        assert_eq!(server.local_staging.available_bytes(), disk - shared);
        let report = server.metrics.render(Default::default());
        let producers: u64 = report
            .lines()
            .filter(|line| line.starts_with("crab_git_pack_producers_total{"))
            .map(|line| {
                line.split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
            })
            .sum();
        assert_eq!(producers, round as u64 + 1);
        eventually(|| {
            server.clones.drop_oldest();
            server.local_staging.available_bytes() == disk
        })
        .await;
    }
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// A repository of three pushes. The files of two exceed one part of a response.
struct Parts {
    requests: Arc<Requests>,
    server: Arc<Server>,
    tip: String,
    /// The pack of a clone.
    pack: Vec<u8>,
    /// The stored object that holds the end of this pack, and that its first part
    /// does not need.
    last: &'static str,
}

impl Parts {
    async fn new() -> Self {
        let requests = Arc::new(Requests::default());
        let server = fixtures::fixture_with_cells(Store::new(requests.clone())).await;
        let (url, stop, http) = serve(&server).await;
        let source = tempfile::tempdir().unwrap();
        let path = source.path();
        success(path, &["init", "-b", "main"]).await;
        for name in ["first", "second", "third"] {
            let mut content = vec![0; LARGE];
            let mut random = blake3::Hasher::new();
            random.update(name.as_bytes());
            random.finalize_xof().fill(&mut content);
            std::fs::write(path.join(name), content).unwrap();
            success(path, &["add", name]).await;
            success(path, &["commit", "-m", name]).await;
            success(path, &["push", &url, "main"]).await;
        }
        let tip = success(path, &["rev-parse", "HEAD"]).await;
        stop.cancel();
        http.await.unwrap();
        let repository = server.repositories.values()[0].clone();
        repository.push_log.flushed().await;
        repository.finish_maintenance().await.unwrap();

        requests.take();
        let pack = pack(clone(&server, &tip, "").await).await;
        eventually(|| server.clones.drop_oldest()).await;
        // A pack ends with its checksum.
        let end = &pack[pack.len() - 84..pack.len() - 20];
        let (bucket, mut last) = (requests.bucket(), None);
        for (verb, path) in requests.take() {
            if verb == "GET" && path.contains("/capsules/") {
                let stored = Path::from(path.as_str());
                let (stored, _) = bucket.get_with_etag(&stored).await.unwrap();
                if stored.windows(end.len()).rev().any(|bytes| bytes == end) {
                    last = Some(path);
                    break;
                }
            }
        }
        Self {
            requests,
            server,
            tip,
            pack,
            last: last.unwrap().leak(),
        }
    }

    /// Ask for a clone, and read what only its first part can have so far.
    async fn read_along(&self) -> (BodyDataStream, Vec<u8>) {
        let reply = clone(&self.server, &self.tip, "").await;
        let mut reply = reply.into_body().into_data_stream();
        let mut read = Vec::new();
        read_until(&mut reply, &mut read, LARGE).await;
        (reply, read)
    }

    async fn close(self) {
        self.server.cancellation.cancel();
        self.server.shutdown_runtimes().await.unwrap();
    }
}

/// Read until there are `bytes`, or until the reply ends.
async fn read_until(reply: &mut BodyDataStream, read: &mut Vec<u8>, bytes: usize) {
    let reading = async {
        while read.len() < bytes
            && let Some(chunk) = reply.next().await
        {
            read.extend_from_slice(&chunk.unwrap());
        }
    };
    tokio::time::timeout(Duration::from_secs(30), reading)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_reads_its_pack_while_the_rest_of_it_is_awaited() {
    let parts = Parts::new().await;
    parts.requests.hold_reads(parts.last);
    let (first, _) = parts.read_along().await;
    // Another client waits for the finished pack. Once the first one has left, it reads
    // along with a pack of its own.
    let next = clone(&parts.server, &parts.tip, "").await;
    let mut next = next.into_body().into_data_stream();
    drop(first);
    let mut read = Vec::new();
    read_until(&mut next, &mut read, LARGE).await;
    parts.requests.release();
    read_until(&mut next, &mut read, usize::MAX).await;
    assert!(pack_in(&read) == parts.pack);
    parts.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_reads_along_hears_that_its_pack_failed() {
    let parts = Parts::new().await;
    let (bucket, last) = (parts.requests.bucket(), Path::from(parts.last));
    let (stored, _) = bucket.get_with_etag(&last).await.unwrap();
    parts.requests.hold_reads(parts.last);
    let (mut reply, mut read) = parts.read_along().await;
    bucket.delete(&last).await.unwrap();
    parts.requests.release();
    read_until(&mut reply, &mut read, usize::MAX).await;
    let failure = String::from_utf8(channel(&read, 3)).unwrap();
    assert!(
        failure.starts_with("Repository transfer failed"),
        "{failure}"
    );
    // The next client starts over.
    bucket.put(&last, stored).await.unwrap();
    let again = pack(clone(&parts.server, &parts.tip, "").await).await;
    assert!(again == parts.pack);
    parts.close().await;
}

/// Nobody may take a part of a pack for all of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_that_a_stopping_server_cannot_finish_fails() {
    let parts = Parts::new().await;
    parts.requests.hold_reads(parts.last);
    let (reply, _) = parts.read_along().await;
    parts.server.cancellation.cancel();
    let rest = tokio::time::timeout(Duration::from_secs(30), reply.collect::<Vec<_>>());
    assert!(rest.await.unwrap().last().is_some_and(Result::is_err));
    parts.requests.release();
    parts.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_pack_serves_clients_with_any_kind_of_reply() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let mut disk = server.local_staging.available_bytes();
    for depth in ["", "000cdeepen 1"] {
        let built = pack(plain_clone(&server, &tip, depth).await).await;
        disk -= built.len() as u64;
        assert_eq!(pack(plain_clone(&server, &tip, depth).await).await, built);
        assert_eq!(pack(clone(&server, &tip, depth).await).await, built);
        // One file served them all.
        assert_eq!(server.local_staging.available_bytes(), disk);
    }
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kept_pack_tells_every_shallow_clone_its_boundary() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let mut replies = Vec::new();
    for _ in 0..2 {
        let reply = plain_clone(&server, &tip, "000cdeepen 1").await;
        replies.push(to_bytes(reply.into_body(), usize::MAX).await.unwrap());
    }
    let opening = format!("0011shallow-info\n0035shallow {tip}\n0001000dpackfile\n");
    assert!(replies[0].starts_with(opening.as_bytes()));
    assert_eq!(replies[0], replies[1]);
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// Push `main` and a branch that is one commit ahead, and return both tips.
async fn push_ahead(path: &std::path::Path, url: &str) -> [String; 2] {
    let mut tips = Vec::new();
    success(path, &["init", "-b", "main"]).await;
    for branch in ["main", "hidden"] {
        success(path, &["checkout", "-B", branch]).await;
        success(path, &["commit", "--allow-empty", "-m", branch]).await;
        success(path, &["push", url, branch]).await;
        tips.push(success(path, &["rev-parse", "HEAD"]).await);
    }
    tips.try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_pack_is_only_for_clients_that_see_its_commit() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let [_, tip] = push_ahead(path, &url).await;
    pack(clone(&server, &tip, "").await).await;
    success(path, &["push", &url, ":hidden"]).await;
    // A client that listed the branch just before its deletion still gets it.
    pack(clone(&server, &tip, "").await).await;
    let repository = server.repositories.get(&("team".into(), "repo".into()));
    repository.unwrap().forget_listed();
    let refused = clone(&server, &tip, "").await;
    assert!(refused.status().is_client_error(), "{}", refused.status());
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_root_shows_its_commit_to_no_client() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let [main, tip] = push_ahead(path, &url).await;
    pack(clone(&server, &tip, "").await).await;
    let repository = &server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let root = &ActionSource::capture(repository, uuid::Uuid::now_v7(), &tip).unwrap();
    let state = &server;
    root.with_leases(
        state,
        repository,
        Default::default(),
        |writers, cancel| async move {
            root.publish(state, repository, None, &writers, &cancel, Vec::new())
                .await
        },
    )
    .await
    .unwrap();
    success(path, &["push", &url, ":hidden"]).await;
    repository.forget_listed();
    let view = repository.open_view().await.unwrap();
    assert!(view.refs().values().any(|kept| *kept == tip));
    for request in [String::new(), format!("0032have {main}\n")] {
        let refused = plain_clone(&server, &tip, &request).await;
        assert!(refused.status().is_client_error(), "{}", refused.status());
    }
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_client_builds_a_pack_whose_first_client_left() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let slots = server.transfer_admission.local_capacity();
    let is_building = || server.transfer_admission.available_permits() == slots - 1;
    let space = &server.local_staging;
    assert!(space.try_acquire(space.capacity()));
    let first = clone(&server, &tip, "").await;
    // They all use up a slot at some time, but must not hold it while they wait.
    let others = (0..2 * slots).map(|index| {
        let kind = if index % 2 == 0 { SIDEBAND_ALL } else { "" };
        plain_clone(&server, &tip, kind)
    });
    let others = join_all(others).await;
    eventually(is_building).await;
    drop(first);
    space.release(space.capacity());
    for pack in join_all(others.into_iter().map(pack)).await {
        assert!(pack.len() > LARGE);
    }
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn kept_packs_give_way_to_new_ones() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let space = &server.local_staging;
    let disk = space.available_bytes();
    let kept = pack(clone(&server, &tip, "").await).await;
    // Less stays free than any pack of this history takes.
    let rest = space.capacity() - kept.len() as u64 - LARGE as u64 / 2;
    assert!(space.try_acquire(rest));
    let shallow = pack(clone(&server, &tip, "000cdeepen 1").await).await;
    assert_eq!(space.available_bytes(), disk - rest - shallow.len() as u64);
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_takes_the_disk_of_a_kept_pack() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let kept = pack(clone(&server, &tip, "").await).await;
    let space = &server.local_staging;
    eventually(|| space.available_bytes() == 8 * 1024 * 1024 * 1024 - kept.len() as u64).await;
    let push = space.reserve(space.available_bytes() + 1, &server.cancellation);
    assert_eq!(space.available_bytes(), kept.len() as u64 - 1);
    drop(push.unwrap());
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pack_stays_while_a_client_downloads_it() {
    let server = fixtures::fixture().await;
    let tip = large_history(&server).await;
    let disk = server.local_staging.available_bytes();
    let unread = clone(&server, &tip, "").await;
    let read = pack(clone(&server, &tip, "").await).await;
    assert!(!server.clones.drop_oldest());
    assert_eq!(pack(unread).await, read);
    eventually(|| server.clones.drop_oldest()).await;
    assert_eq!(server.local_staging.available_bytes(), disk);
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_a_partial_clone_needs_is_not_kept() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    success(path, &["init", "-b", "main"]).await;
    std::fs::write(path.join("file"), "content").unwrap();
    success(path, &["add", "file"]).await;
    success(path, &["commit", "-m", "file"]).await;
    success(path, &["push", &url, "main"]).await;
    let file = success(path, &["rev-parse", "HEAD:file"]).await;
    pack(clone(&server, &file, "").await).await;
    assert!(server.clones.entries().is_empty());
    let commit = success(path, &["rev-parse", "HEAD"]).await;
    pack(clone(&server, &commit, "").await).await;
    assert_eq!(server.clones.entries().len(), 1);
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

/// Push three versions of a file, and return their commits.
async fn push_versions(path: &std::path::Path, url: &str) -> [String; 3] {
    success(path, &["init", "-b", "main"]).await;
    let mut commits = Vec::new();
    for version in ["first", "second", "third"] {
        std::fs::write(path.join("file"), version).unwrap();
        success(path, &["add", "file"]).await;
        success(path, &["commit", "-m", version]).await;
        success(path, &["push", url, "main"]).await;
        commits.push(success(path, &["rev-parse", "HEAD"]).await);
    }
    commits.try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn clients_that_name_the_same_haves_share_the_pack_of_an_update() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let [_, old, tip] = push_versions(source.path(), &url).await;
    let own = "1".repeat(40);
    // The third client takes no deltas against what it has. The last one also has a
    // commit of its own.
    let have = format!("0032have {old}\n");
    for (request, kept) in [
        (format!("000dthin-pack{have}"), 1),
        (format!("000dthin-pack{have}"), 1),
        (have.clone(), 2),
        (format!("{have}0032have {own}\n"), 3),
    ] {
        let update = pack(plain_clone(&server, &tip, &request).await).await;
        assert_eq!(update[8..12], 3_u32.to_be_bytes(), "{request}");
        assert_eq!(server.clones.entries().len(), kept, "{request}");
    }
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_update_acknowledges_the_haves_of_each_client_in_its_order() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let [older, old, tip] = push_versions(source.path(), &url).await;
    for [first, second] in [[&older, &old], [&old, &older]] {
        let request = format!(
            "0012command=fetch\n00010032want {tip}\n0032have {first}\n0032have {second}\n0000"
        );
        let request = upload_pack(Body::from(request));
        let reply = router(Arc::clone(&server)).oneshot(request).await.unwrap();
        let reply = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        let opening = format!(
            "0014acknowledgments\n0031ACK {first}\n0031ACK {second}\n000aready\n0001000dpackfile\n"
        );
        assert!(reply.starts_with(opening.as_bytes()), "{opening}");
    }
    assert_eq!(server.clones.entries().len(), 1);
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_client_builds_an_update_whose_first_client_left() {
    let server = fixtures::fixture().await;
    let (url, stop, http) = serve(&server).await;
    let source = tempfile::tempdir().unwrap();
    let [_, old, tip] = push_versions(source.path(), &url).await;
    let have = format!("0032have {old}\n");
    pack(plain_clone(&server, &tip, &have).await).await;
    let key = server.clones.entries().keys().next().unwrap().clone();
    eventually(|| server.clones.drop_oldest()).await;

    let first = server.clones.join(key, &server.metrics);
    assert!(first.is_first);
    let leave = async {
        eventually(|| Arc::strong_count(&first.shared) == 3).await;
        drop(first);
    };
    let (next, ()) = tokio::join!(plain_clone(&server, &tip, &have), leave);
    assert_eq!(pack(next).await[8..12], 3_u32.to_be_bytes());
    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

fn key() -> Key {
    Key {
        repository: RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        wants: Vec::new(),
        haves: Vec::new(),
        #[cfg(feature = "git-assembly-qualification")]
        binding: None,
        is_thin: false,
        deepen: None,
        deepen_since: None,
        filter: UploadPackFilter::None,
        tags: None,
    }
}

#[cfg(feature = "git-assembly-qualification")]
#[test]
fn a_qualified_clone_cannot_share_across_captures_or_cell_epochs() {
    let binding = crate::git::assembly::Binding {
        repository: uuid::Uuid::nil(),
        placement: 1,
        epoch: 2,
        capture: [3; 32],
    };
    let bound = key().bind(Some(binding));
    assert!(bound != key());
    assert!(bound == key().bind(Some(binding)));
    for changed in [
        crate::git::assembly::Binding {
            epoch: 3,
            ..binding
        },
        crate::git::assembly::Binding {
            capture: [4; 32],
            ..binding
        },
    ] {
        assert!(bound != key().bind(Some(changed)));
    }
}

#[test]
fn clone_admission_requires_every_distinct_tip_and_ignores_peeled_targets() {
    let [branch, tag, peeled] = (*b"abc").map(|byte| ObjectId::from_hex(&[byte; 40]).unwrap());
    let refs = RepositoryRefs {
        entries: vec![
            crab_remote_git::RepositoryRef {
                name: "refs/heads/main".into(),
                target: branch,
                peeled: None,
            },
            crab_remote_git::RepositoryRef {
                name: "refs/tags/v1".into(),
                target: tag,
                peeled: Some(peeled),
            },
        ],
        ..Default::default()
    };
    for (wants, expected) in [
        (vec![], false),
        (vec![branch], true),
        (vec![tag, branch, tag], true),
        (vec![peeled], false),
        (vec![branch, peeled], false),
    ] {
        assert_eq!(wants_tips(&refs, &wants), expected, "{wants:?}");
    }
}

#[tokio::test]
async fn others_wait_until_the_first_client_builds_or_leaves() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let [first, second] = std::array::from_fn(|_| clones.join(key(), &metrics));
    let open = CancellationToken::new();
    let build = second.pack(&open, async { Err(GitError::Busy) }, metrics.fetch(false));
    tokio::pin!(build);
    assert!(futures_util::poll!(&mut build).is_pending());
    drop(first);
    assert!(matches!(build.await, Err(GitError::Busy)));
}

#[tokio::test]
async fn a_cancelled_waiter_leaves_before_and_during_generation() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let [first, second, third] = std::array::from_fn(|_| clones.join(key(), &metrics));
    let wait = async |joined: &Joined| {
        let client = CancellationToken::new();
        let never = async { panic!("a waiter must not take over") };
        let waiting = joined.pack(&client, never, metrics.fetch(false));
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        client.cancel();
        assert!(matches!(
            futures_util::poll!(&mut waiting),
            std::task::Poll::Ready(Err(GitError::Cancelled))
        ));
    };
    wait(&second).await;
    let owner = CancellationToken::new();
    let release = CancellationToken::new();
    let building = first.pack(
        &owner,
        async {
            release.cancelled().await;
            Err(GitError::Busy)
        },
        metrics.fetch(false),
    );
    tokio::pin!(building);
    assert!(futures_util::poll!(&mut building).is_pending());
    wait(&third).await;
    release.cancel();
    assert!(matches!(building.await, Err(GitError::Busy)));
}

#[tokio::test]
async fn a_replacement_producer_finishes_cleanup_after_cancellation() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let [first, second, third] = std::array::from_fn(|_| clones.join(key(), &metrics));
    drop(first);
    let client = CancellationToken::new();
    let finished = CancellationToken::new();
    let replacement = second.pack(
        &client,
        async {
            client.cancelled().await;
            finished.cancelled().await;
            Err(GitError::Cancelled)
        },
        metrics.fetch(false),
    );
    tokio::pin!(replacement);
    assert!(futures_util::poll!(&mut replacement).is_pending());
    client.cancel();
    assert!(futures_util::poll!(&mut replacement).is_pending());
    finished.cancel();
    assert!(matches!(replacement.await, Err(GitError::Cancelled)));
    let open = CancellationToken::new();
    let retry = third
        .pack(&open, async { Err(GitError::Busy) }, metrics.fetch(false))
        .await;
    assert!(matches!(retry, Err(GitError::Busy)));
}

#[tokio::test]
async fn clients_share_a_failure_unless_it_is_one_of_their_own() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let [first, second, third, fourth] = std::array::from_fn(|_| clones.join(key(), &metrics));
    let open = CancellationToken::new();
    let left = CancellationToken::new();
    left.cancel();

    let result = first
        .pack(
            &left,
            async { Err(GitError::NotFound) },
            metrics.fetch(false),
        )
        .await;
    assert!(matches!(result, Err(GitError::NotFound)));
    let result = second
        .pack(&open, async { Err(GitError::Busy) }, metrics.fetch(false))
        .await;
    assert!(matches!(result, Err(GitError::Busy)));
    let result = third
        .pack(
            &open,
            async { Err(GitError::NotFound) },
            metrics.fetch(false),
        )
        .await;
    assert!(matches!(result, Err(GitError::Shared(_))));
    let result = fourth
        .pack(&open, async { Err(GitError::Busy) }, metrics.fetch(false))
        .await;
    let Err(GitError::Shared(error)) = result else {
        panic!("a waiting client takes the third one's failure");
    };
    assert!(matches!(*error, GitError::NotFound));

    // The next client tries again.
    assert!(clones.join(key(), &metrics).is_first);
}

#[tokio::test]
async fn packs_of_updates_give_way_before_those_of_clones() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let update = Key {
        haves: vec![ObjectId::null(gix_hash::Kind::Sha1)],
        ..key()
    };
    for key in [key(), update] {
        let joined = clones.join(key, &metrics);
        let built = joined.shared.pack.set(Err(Arc::new(GitError::Busy)));
        assert!(built.is_ok());
    }
    assert!(clones.drop_oldest());
    assert!(clones.entries().contains_key(&key()));
}

#[tokio::test(start_paused = true)]
async fn a_clone_waits_only_briefly_before_its_reply_starts() {
    let (clones, metrics) = (Arc::new(Clones::default()), Metrics::new().unwrap());
    let [first, second] = std::array::from_fn(|_| clones.join(key(), &metrics));
    let began = Instant::now();
    assert!(!second.is_built_within(SILENCE, metrics.fetch(false)).await);
    assert_eq!(began.elapsed(), SILENCE);

    let build = async {
        tokio::time::sleep(SILENCE / 2).await;
        Err(GitError::NotFound)
    };
    let open = CancellationToken::new();
    let (result, is_built) = tokio::join!(
        first.pack(&open, build, metrics.fetch(false)),
        second.is_built_within(SILENCE, metrics.fetch(false)),
    );
    assert!(matches!(result, Err(GitError::Shared(_))) && is_built);
}
