//! Public Git requests across two native Cellule nodes and the private assembly listener.

use super::*;
use crate::server::Server;
use crab_coordination::read_retention::load_read_retention_root;

async fn fetch_tip(remote: &str, tip: &str) -> reqwest::Response {
    let request = format!("0012command=fetch\n00010032want {tip}\n0009done\n0000");
    let response = post(remote, "git-upload-pack", request).await;
    assert_eq!(response.status(), StatusCode::OK);
    response
}

fn assert_withheld(body: &[u8]) {
    // The non-multiplexed packfile header and empty keepalives are legal.
    // A data channel carrying even a prefix of the pack is not.
    assert!(crate::tests::git::sideband_channel(body, 1).is_empty());
    assert!(!crate::tests::git::sideband_channel(body, 3).is_empty());
}

async fn assembly_peer(
    fleet: &Fleet,
    owner: &Host,
    repo: &Repository,
    reads: &Arc<Requests>,
) -> Host {
    let server = owner.server.as_ref().unwrap();
    let proof = owner.cells.client.repository_owner(repo.id).await.unwrap();
    // A live overlay is intentionally local. Close the log so this test
    // exercises the settled capture that a second process can reopen.
    drop(
        repo.push_log
            .settle(server, repo, proof.epoch)
            .await
            .unwrap(),
    );
    let peer = fleet.start("pack-worker", reads).await;
    let inventory = server.iceberg.fleet.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while inventory.peers().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    peer
}

fn assert_builds(owner: &Server, expected_producers: u64, accepted: u64, completed: u64) {
    let report = owner.metrics.render(Default::default());
    // A local cache miss could build another pack without a peer offer.
    // Count every producer to distinguish reuse from that second build.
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
    assert_eq!(producers, expected_producers);
    for (event, count) in [
        ("offered", accepted),
        ("accepted", accepted),
        ("completed_remote", completed),
        ("refused", 0),
        ("rebuilt_local", 0),
    ] {
        let expected = format!(r#"crab_git_assembly_events_total{{event="{event}"}} {count}"#);
        assert!(report.lines().any(|line| line == expected), "{expected}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stock_git_reuses_one_verified_peer_pack_then_fetches_the_new_tip_locally() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let peer = assembly_peer(&fleet, &owner, &repo, &requests.peer()).await;
    let initial = success(&path, &["rev-parse", "HEAD"]).await;
    let root = fleet.local.path();
    for (client, host) in [("direct", &owner), ("relayed", &peer)] {
        success(
            root,
            &["-c", "fetch.fsckObjects=true", "clone", &url(host), client],
        )
        .await;
        let checkout = root.join(client);
        assert_eq!(success(&checkout, &["rev-parse", "HEAD"]).await, initial);
        success(&checkout, &["fsck", "--strict"]).await;
        assert_builds(owner.server.as_ref().unwrap(), 1, 1, 1);
    }
    let tip = commit(&path, "incremental").await;
    success(&path, &["push", &url(&owner), "main"]).await;
    let checkout = root.join("relayed");
    success(&checkout, &["fetch", "origin", "main"]).await;
    assert_eq!(success(&checkout, &["rev-parse", "FETCH_HEAD"]).await, tip);
    success(&checkout, &["fsck", "--strict"]).await;
    assert_builds(owner.server.as_ref().unwrap(), 2, 1, 1);
    peer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revocation_during_peer_execution_withholds_the_verified_pack() {
    let requests = Arc::new(Requests::default());
    let fleet = Fleet::with_accounts(&requests).await;
    let owner = fleet.start("owner", &requests).await;
    let token = fleet.token(&owner).await;
    let server = owner.server.as_ref().unwrap();
    let repo = server.repositories.by_id(token.repository).unwrap();
    let checkout = fleet.local.path().join("writer");
    std::fs::create_dir(&checkout).unwrap();
    success(&checkout, &["init", "--initial-branch=main", "."]).await;
    let tip = commit(&checkout, "private").await;
    let remote = url(&owner).replacen("//", &format!("//crab:{}@", token.secret), 1);
    // The normal success helper prints arguments on failure.
    assert!(
        git(&checkout, &["push", &remote, "main"])
            .await
            .status
            .success()
    );
    let reads = requests.peer();
    let peer = assembly_peer(&fleet, &owner, &repo, &reads).await;
    let worker = peer.server.as_ref().unwrap();
    let disk = worker.local_staging.available_bytes();
    let (response, claim) = held_fetch(&remote, &reads, &tip).await;
    assert_builds(server, 1, 1, 0);
    let accounts = fleet.accounts.as_ref().unwrap();
    let revoked = accounts
        .write(Method::DELETE, &token.path, &token.cookie, json!({}))
        .await;
    reads.release();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let body = tokio::time::timeout(Duration::from_secs(30), response.bytes())
        .await
        .unwrap()
        .unwrap();
    assert_builds(server, 1, 1, 1);
    assert_withheld(&body);
    assert_eq!(token.list(&owner).await, StatusCode::UNAUTHORIZED);
    drained(worker, &reads, &claim, disk).await;
    peer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
    fleet.accounts.unwrap().close().await;
}

/// Wait for the worker to adopt its own claim and start reading a pinned run.
/// Receiving HTTP headers alone can mean the owner just sent a keepalive.
async fn held_fetch(
    remote: &str,
    reads: &Requests,
    tip: &str,
) -> (reqwest::Response, object_store::path::Path) {
    reads.take();
    reads.hold_reads(LEAVES);
    tokio::time::timeout(Duration::from_secs(30), async {
        let response = fetch_tip(remote, tip).await;
        let mut claim = None;
        loop {
            for (verb, key) in reads.take() {
                if verb == "PUT" && key.contains("/v2/readers/") && key.ends_with("/claim") {
                    claim = Some(object_store::path::Path::from(key));
                } else if verb == "GET" && key.contains(LEAVES) {
                    let claim = claim.expect("worker read before claim adoption");
                    let root = load_read_retention_root(reads.bucket().inner(), &claim)
                        .await
                        .unwrap();
                    assert!(root.is_some());
                    return (response, claim);
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not read a pinned run")
}

async fn drained(worker: &Server, reads: &Requests, claim: &object_store::path::Path, disk: u64) {
    let admission = &worker.transfer_admission;
    let bucket = reads.bucket();
    tokio::time::timeout(Duration::from_secs(15), async {
        while admission.available_permits() != admission.local_capacity()
            || worker.local_staging.available_bytes() != disk
            || load_read_retention_root(bucket.inner(), claim)
                .await
                .unwrap()
                .is_some()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker retained capacity, staging or its read claim");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_during_peer_execution_drains_then_allows_a_fresh_clone() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let reads = requests.peer();
    let peer = assembly_peer(&fleet, &owner, &repo, &reads).await;
    let worker = peer.server.as_ref().unwrap();
    let disk = worker.local_staging.available_bytes();
    let server = owner.server.as_ref().unwrap();
    let slots = &server.transfer_admission;
    let (response, claim) = held_fetch(&url(&owner), &reads, &tip).await;
    assert!(slots.available_permits() < slots.local_capacity());
    assert_builds(server, 1, 1, 0);
    // Leave storage blocked until the client disconnect reaches the owner.
    // A successful build racing cleanup must not satisfy the next request.
    drop(response);
    tokio::time::timeout(Duration::from_secs(15), async {
        let cancelled = r#"crab_git_assembly_events_total{event="worker_cancelled"} 1"#;
        while slots.available_permits() != slots.local_capacity()
            || !worker
                .metrics
                .render(Default::default())
                .lines()
                .any(|line| line == cancelled)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("disconnect did not reach both nodes");
    reads.release();
    drained(worker, &reads, &claim, disk).await;
    assert_builds(server, 1, 1, 0);
    let retry = fetch_tip(&url(&owner), &tip).await.bytes().await.unwrap();
    assert!(crate::tests::git::sideband_channel(&retry, 1).starts_with(b"PACK"));
    assert!(crate::tests::git::sideband_channel(&retry, 3).is_empty());
    assert_builds(server, 2, 2, 1);
    peer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_during_peer_execution_fences_the_old_reply_and_serves_the_new_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let reads = requests.peer();
    let peer = assembly_peer(&fleet, &owner, &repo, &reads).await;
    let worker = peer.server.as_ref().unwrap();
    let disk = worker.local_staging.available_bytes();
    let server = owner.server.as_ref().unwrap().clone();
    let before = owner.cells.client.repository_owner(repo.id).await.unwrap();
    assert!(server.owns_repository(&before));
    let (response, claim) = held_fetch(&url(&owner), &reads, &tip).await;
    assert_builds(&server, 1, 1, 0);
    // Let Cellule transfer the actual repository while graceful HTTP shutdown
    // waits on the old reply. The worker must reject its own predecessor's job.
    let takeover = async {
        loop {
            if let Ok(proof) = peer.cells.client.repository_owner(repo.id).await
                && proof.epoch != before.epoch
                && worker.owns_repository(&proof)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            load_read_retention_root(reads.bucket().inner(), &claim)
                .await
                .unwrap()
                .is_some()
        );
        reads.release();
        assert_withheld(&response.bytes().await.unwrap());
    };
    tokio::time::timeout(Duration::from_secs(75), async {
        tokio::join!(owner.stop(ShutdownMode::Handoff), takeover);
    })
    .await
    .expect("handoff never fenced the pending response");
    drained(worker, &reads, &claim, disk).await;
    assert_builds(&server, 1, 1, 0);
    let root = fleet.local.path();
    success(root, &["clone", &url(&peer), "recovered"]).await;
    let checkout = root.join("recovered");
    assert_eq!(success(&checkout, &["rev-parse", "HEAD"]).await, tip);
    success(&checkout, &["fsck", "--strict"]).await;
    peer.stop(ShutdownMode::Preserve).await;
}
