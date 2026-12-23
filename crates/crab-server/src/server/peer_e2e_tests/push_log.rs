//! Native pushes that the Repository Cell commits before the origin has them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use crab_lfs::LfsLockManager;
use crab_storage::{Store, StoreLayout, VerifiedReadCache};
use crab_write::capsule_protocol::{InstalledHeads, install_logged, open_root};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Bucket, Host, ShutdownMode};
use crate::{
    cells::{
        Address,
        repository::{
            GetRepositoryLifecycle, ReplaceRepositoryLifecycle, ReplaceRepositoryLifecycleInput,
            git_log,
        },
    },
    git::receive::fence,
    repository::{MaintenanceTrigger, Repository, maintenance},
    storage_root::StorageRoot,
    tests::{
        git::{git, success},
        requests::Requests,
        tls::IdentityFiles,
    },
};

/// Every object of `team/repo`.
const REPOSITORY: &str = "push-log/team/repo/";
/// The root and the ref heads of `team/repo`.
const REFS: &str = "push-log/team/repo/v2/r";
const LEAVES: &str = "/v2/capsules/";
const HEADS: &str = "/v2/refs/heads/";

/// Repository servers that share one Cell bucket and one object store.
struct Fleet {
    local: tempfile::TempDir,
    files: IdentityFiles,
    cells: Bucket,
}

impl Fleet {
    fn new() -> Self {
        let local = tempfile::tempdir().unwrap();
        let cells = Bucket::open_dev(&local.path().join("cellar.sqlite")).unwrap();
        Self {
            files: IdentityFiles::generate(),
            local,
            cells,
        }
    }

    async fn start(&self, name: &str, requests: &Arc<Requests>) -> Host {
        // The server's own store also reuses verified reads of one bound target.
        let store = Store::new(requests.clone())
            .with_target_identity([7; 32])
            .with_verified_read_cache(VerifiedReadCache::new(1 << 20));
        Host::start_with_catalog(
            self.local.path(),
            name,
            &self.files,
            (self.cells.clone(), self.cells.clone()),
            crate::CellDurabilityMode::Object,
            Some(StorageRoot::memory(store, "push-log")),
        )
        .await
    }

    /// Create `team/repo` and a checkout whose `main` it already has.
    async fn repository(&self, host: &Host) -> (Arc<Repository>, PathBuf) {
        let record = host.create_repository("repo").await;
        let server = host.server.as_ref().unwrap();
        let path = self.local.path().join("checkout");
        std::fs::create_dir(&path).unwrap();
        success(&path, &["init", "--initial-branch=main", "."]).await;
        commit(&path, "first").await;
        success(&path, &["push", &url(host), "main"]).await;
        (server.repositories.by_id(record.id).unwrap(), path)
    }
}

fn url(host: &Host) -> String {
    format!("{}/git/team/repo.git", host.origin)
}

/// Commit `text` as the file of the same name.
async fn commit(path: &Path, text: &str) -> String {
    std::fs::write(path.join(text), text).unwrap();
    success(path, &["add", "."]).await;
    success(path, &["commit", "-m", text]).await;
    success(path, &["rev-parse", "HEAD"]).await
}

async fn remote_tip(path: &Path, host: &Host, branch: &str) -> String {
    let refs = success(path, &["ls-remote", &url(host), branch]).await;
    refs.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

async fn origin_tip(requests: &Requests, repo: &Repository, branch: &str) -> Option<String> {
    requests.refs(repo).await.remove(branch)
}

async fn wait_for_origin(requests: &Requests, repo: &Repository, branch: &str, oid: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while origin_tip(requests, repo, branch).await.as_deref() != Some(oid) {
        assert!(Instant::now() < deadline, "the origin never showed {oid}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_is_readable_before_the_origin_has_it() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    requests.hold(LEAVES);
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    // A later push builds on one that the origin still lacks.
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&host), "main"]).await;

    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, third);
    let clone = fleet.local.path().join("clone");
    let clone_path = clone.to_str().unwrap();
    success(&path, &["clone", &url(&host), clone_path]).await;
    assert_eq!(success(&clone, &["rev-parse", "HEAD~1"]).await, second);
    success(&clone, &["fsck", "--strict"]).await;
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(first.as_str()));

    requests.release();
    wait_for_origin(&requests, &repo, "refs/heads/main", &third).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_owner_installs_pushes_that_a_lost_owner_accepted() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("lost-owner", &requests).await;
    let (repo, path) = fleet.repository(&first).await;
    requests.hold(LEAVES);
    commit(&path, "second").await;
    success(&path, &["push", &url(&first), "main"]).await;
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&first), "main"]).await;

    // This owner never drains its worker, which stays blocked in an upload.
    let other = requests.peer();
    let second = fleet.start("next-owner", &other).await;
    first.stop(ShutdownMode::Handoff).await;
    assert_eq!(remote_tip(&path, &second, "refs/heads/main").await, third);
    // Recovery finished before that read, so the bucket alone proves the push.
    let origin = origin_tip(&other, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(third.as_str()));
    let fourth = commit(&path, "fourth").await;
    success(&path, &["push", &url(&second), "main"]).await;
    wait_for_origin(&other, &repo, "refs/heads/main", &fourth).await;

    // The late writes of the previous owner change nothing.
    requests.release();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let origin = origin_tip(&other, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(fourth.as_str()));
    let fifth = commit(&path, "fifth").await;
    success(&path, &["push", &url(&second), "main"]).await;
    wait_for_origin(&other, &repo, "refs/heads/main", &fifth).await;
    second.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_continues_from_a_head_on_any_page_of_the_log() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("lost-owner", &requests).await;
    let (repo, path) = fleet.repository(&first).await;
    requests.hold(LEAVES);
    let mut tip = String::new();
    for index in 0..=git_log::PAGE {
        tip = commit(&path, &format!("push-{index}")).await;
        success(&path, &["push", &url(&first), "main"]).await;
    }
    // The lost owner wrote its newest head and stopped before it told the log.
    let mut entries: Vec<(u64, git_log::Entry)> = Vec::new();
    loop {
        let after = entries.last().map_or(0, |(sequence, _)| *sequence);
        let query = first
            .cells
            .client
            .query::<git_log::Load>(repo.id, None, after);
        let page = query.await.unwrap().output;
        if page.entries.is_empty() {
            break;
        }
        entries.extend(page.entries);
    }
    assert!(entries.len() > git_log::PAGE);
    let origin = StoreLayout::with_global_prefix(
        requests.bucket(),
        repo.layout.repo_prefix().to_owned(),
        repo.layout.global_prefix().to_owned(),
    );
    let root = open_root(&origin).await.unwrap();
    let heads: Vec<_> = entries.iter().map(|(_, entry)| &*entry.heads).collect();
    let mut installed = InstalledHeads::default();
    install_logged(&origin, root.record().root(), &heads, &mut installed)
        .await
        .unwrap();

    let other = requests.peer();
    let second = fleet.start("next-owner", &other).await;
    first.stop(ShutdownMode::Handoff).await;
    assert_eq!(remote_tip(&path, &second, "refs/heads/main").await, tip);
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &url(&second), clone.to_str().unwrap()]).await;
    success(&clone, &["fsck", "--strict"]).await;
    requests.release();
    second.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_publication_waits_for_accepted_pushes() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    requests.hold(HEADS);
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    // The log takes only branches and tags. Notes need that head at the origin.
    let remote = url(&host);
    let notes = ["push", remote.as_str(), "HEAD:refs/notes/builds"];
    let notes = success(&path, &notes);
    tokio::pin!(notes);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut notes).await;
    assert!(early.is_err());
    requests.release();
    notes.await;
    for name in ["refs/heads/main", "refs/notes/builds"] {
        let origin = origin_tip(&requests, &repo, name).await;
        assert_eq!(origin.as_deref(), Some(second.as_str()));
    }
    // The log opens again after the direct publication.
    let third = commit(&path, "third").await;
    success(&path, &["push", &remote, "main"]).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &third).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_pushes_and_direct_publications_keep_every_ref() {
    const WRITERS: usize = 4;
    const ROUNDS: usize = 6;
    /// Every writer publishes directly once in this many rounds.
    const DIRECT: usize = 3;
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let writer = async |index: usize| {
        let clone = fleet.local.path().join(format!("writer-{index}"));
        let clone_path = clone.to_str().unwrap();
        success(&path, &["clone", &remote, clone_path]).await;
        let branch = format!("refs/heads/writer-{index}");
        let refspec = format!("HEAD:{branch}");
        let mut tip = String::new();
        for round in 0..ROUNDS {
            tip = commit(&clone, &format!("writer-{index}-{round}")).await;
            success(&clone, &["push", &remote, &refspec]).await;
            assert_eq!(remote_tip(&clone, &host, &branch).await, tip);
            if round % DIRECT == index % DIRECT {
                let notes = format!("HEAD:refs/notes/writer-{index}-{round}");
                success(&clone, &["push", &remote, &notes]).await;
            }
        }
        let tag = format!("HEAD:refs/tags/writer-{index}");
        success(&clone, &["push", &remote, &tag]).await;
        (branch, tip)
    };
    let tips = futures_util::future::join_all((0..WRITERS).map(writer)).await;
    for (branch, tip) in &tips {
        assert_eq!(&remote_tip(&path, &host, branch).await, tip);
        wait_for_origin(&requests, &repo, branch, tip).await;
    }
    let mirror = fleet.local.path().join("mirror");
    success(
        &path,
        &["clone", "--mirror", &remote, mirror.to_str().unwrap()],
    )
    .await;
    success(&mirror, &["fsck", "--strict"]).await;
    let count = success(&mirror, &["for-each-ref", "--format=%(refname)"]).await;
    let refs = 1 + WRITERS * (2 + ROUNDS / DIRECT);
    assert_eq!(count.lines().count(), refs);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_push_is_rejected_by_the_live_branch() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&host).await;
    let other = fleet.local.path().join("other");
    success(&path, &["clone", &url(&host), other.to_str().unwrap()]).await;
    requests.hold(LEAVES);
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    commit(&other, "conflicting").await;
    let rejected = git(&other, &["push", &url(&host), "main"]).await;
    assert!(!rejected.status.success());
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    requests.release();
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_push_can_create_move_and_delete_refs_before_the_origin_has_them() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    success(&path, &["tag", "-a", "v1", "-m", "release"]).await;
    let tag = success(&path, &["rev-parse", "v1"]).await;
    requests.hold(LEAVES);
    let create = ["HEAD:refs/heads/topic", "HEAD:refs/heads/old", "v1"];
    success(&path, &[&["push", &remote][..], &create].concat()).await;
    let second = commit(&path, "second").await;
    let mixed = ["main", "HEAD:refs/heads/topic", ":refs/heads/old"];
    success(&path, &[&["push", &remote][..], &mixed].concat()).await;

    let shown = success(&path, &["ls-remote", &remote]).await;
    let expected = format!(
        "{second}\tHEAD\n{second}\trefs/heads/main\n{second}\trefs/heads/topic\n\
         {tag}\trefs/tags/v1\n{first}\trefs/tags/v1^{{}}"
    );
    assert_eq!(shown, expected);
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &remote, clone.to_str().unwrap()]).await;
    success(&clone, &["fsck", "--strict"]).await;
    assert_eq!(success(&clone, &["rev-parse", "v1^{commit}"]).await, first);
    let before = BTreeMap::from([("refs/heads/main".to_owned(), first)]);
    assert_eq!(requests.refs(&repo).await, before);

    requests.release();
    wait_for_origin(&requests, &repo, "refs/heads/topic", &second).await;
    repo.push_log.flushed().await;
    let after = BTreeMap::from([
        ("refs/heads/main".to_owned(), second.clone()),
        ("refs/heads/topic".to_owned(), second),
        ("refs/tags/v1".to_owned(), tag),
    ]);
    assert_eq!(requests.refs(&repo).await, after);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_new_refs_cannot_conflict_by_name() {
    const ROUNDS: usize = 6;
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    for round in 0..ROUNDS {
        let name = format!("refs/heads/round-{round}");
        let (outer, inner) = (format!("HEAD:{name}"), format!("HEAD:{name}/inner"));
        let push = ["push", remote.as_str()];
        let (outer, inner) = ([push[0], push[1], &outer], [push[0], push[1], &inner]);
        let (outer, inner) = tokio::join!(git(&path, &outer), git(&path, &inner));
        assert_ne!(outer.status.success(), inner.status.success());
    }
    let shown = success(&path, &["ls-remote", "--heads", &remote]).await;
    assert_eq!(shown.lines().count(), 1 + ROUNDS);
    repo.push_log.flushed().await;
    assert_eq!(requests.refs(&repo).await.len(), 1 + ROUNDS);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_reports_its_commit_or_commits_again() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let topic = "refs/heads/topic";
    let command = format!("{tip} {} {topic}\0report-status", "0".repeat(40));
    let command = format!("{:04x}{command}0000", command.len() + 4);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let delete = async || {
        let response = http
            .post(format!("{remote}/git-receive-pack"))
            .header("content-type", "application/x-git-receive-pack-request")
            .body(command.clone())
            .send();
        response.await.unwrap().text().await.unwrap()
    };
    // Git sends the same bytes for every creation at a commit the server has.
    for _ in 0..3 {
        success(&path, &["push", &remote, "HEAD:refs/heads/topic"]).await;
        assert_eq!(remote_tip(&path, &host, topic).await, tip);
        // A client that lost the first reply sends the deletion again.
        for _ in 0..2 {
            let report = delete().await;
            assert!(report.contains("ok refs/heads/topic"), "{report}");
            assert_eq!(remote_tip(&path, &host, topic).await, "");
        }
    }
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_merged_branch_moves_its_dependent_pull_request() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let cells = host.server.as_ref().unwrap().cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let pulls = format!("{}/api/repos/team/repo/pulls", host.origin);
    let send = async |address: String, body: Value| -> Value {
        let request = http.post(address).json(&body);
        let request = request.header("x-crab-repository-id", repo.id.to_string());
        let response = request.send().await.unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert!(status.is_success(), "{status}: {body}");
        serde_json::from_str(&body).unwrap_or_default()
    };
    let open = async |head: &str, base: &str| {
        success(&path, &["switch", "-c", head]).await;
        commit(&path, head).await;
        success(&path, &["push", &remote, head]).await;
        let body = json!({
            "request_id": Uuid::now_v7(), "title": head, "body": "",
            "base_ref": format!("refs/heads/{base}"), "head_ref": format!("refs/heads/{head}"),
        });
        send(pulls.clone(), body).await
    };
    let parent = open("feature", "main").await;
    let child = open("layer", "feature").await;
    let merge = json!({
        "request_id": Uuid::now_v7(), "version": parent["version"], "method": "fast_forward",
        "base_oid": parent["base_oid"], "head_oid": parent["head_oid"],
    });
    send(format!("{pulls}/{}/merge", parent["number"]), merge).await;
    // The push that deletes the merged base starts in the log.
    let fifth = commit(&path, "later").await;
    success(&path, &["push", &remote, "layer"]).await;
    success(&path, &["push", &remote, "--delete", "feature"]).await;

    let child = http.get(format!("{pulls}/{}", child["number"])).send();
    let child: Value = child.await.unwrap().json().await.unwrap();
    assert_eq!(child["base_ref"], "refs/heads/main");
    assert_eq!(remote_tip(&path, &host, "refs/heads/feature").await, "");
    assert_eq!(remote_tip(&path, &host, "refs/heads/layer").await, fifth);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_pushes_and_clones_start_their_replies_early() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("first-owner", &requests).await;
    let (_, path) = fleet.repository(&first).await;
    let notes = "refs/notes/builds";
    let refspec = format!("HEAD:{notes}");
    success(&path, &["push", &url(&first), &refspec]).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = async |host: &Host, service: &str, body: String| {
        let request = http
            .post(format!("{}/{service}", url(host)))
            .header("content-type", format!("application/x-{service}-request"))
            .header("git-protocol", "version=2")
            .body(body);
        request.send().await.unwrap()
    };
    let packet = |line: &str| format!("{:04x}{line}", line.len() + 4);

    // The log takes only branches and tags. This deletion waits for them.
    requests.hold(HEADS);
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&first), "main"]).await;
    let zero = "0".repeat(40);
    let command = format!("{tip} {zero} {notes}\0report-status side-band-64k");
    let command = packet(&command) + "0000";
    let reply = post(&first, "git-receive-pack", command).await;
    requests.release();
    let report = reply.text().await.unwrap();
    assert!(report.starts_with("0005\u{1}"), "{report}");
    assert!(report.contains(&format!("ok {notes}")), "{report}");

    // The next owner has no cached leaves, so its first clones wait for them.
    let other = requests.peer();
    let next = fleet.start("next-owner", &other).await;
    first.stop(ShutdownMode::Handoff).await;
    assert_eq!(remote_tip(&path, &next, "refs/heads/main").await, second);
    other.hold_reads(LEAVES);
    let want = format!("want {second}\n");
    let command = [
        "command=fetch".to_owned(),
        "sideband-all".into(),
        want,
        "done\n".into(),
    ];
    let [command, sideband, want, done] = command.map(|line| packet(&line));
    let command = format!("{command}0001{sideband}{want}{done}0000");
    let slow = async {
        let reply = post(&next, "git-upload-pack", command).await;
        // Let the reply of the stock client start as well.
        tokio::time::sleep(Duration::from_secs(2)).await;
        other.release();
        reply.bytes().await.unwrap()
    };
    let clone = fleet.local.path().join("clone");
    let remote = url(&next);
    let clone_args = ["clone", remote.as_str(), clone.to_str().unwrap()];
    let (pack, _) = tokio::join!(slow, success(&path, &clone_args));
    assert!(pack.starts_with(b"0005\x02"));
    let section = b"000e\x01packfile\n";
    assert!(pack.windows(section.len()).any(|bytes| bytes == section));
    success(&clone, &["fsck", "--strict"]).await;
    assert_eq!(success(&clone, &["rev-parse", "HEAD"]).await, second);
    next.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_leaves_accepted_pushes_at_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let server = host.server.clone().unwrap();
    server.cancellation.cancel();
    server.receives.close();
    server.receives.wait().await;
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(second.as_str()));
    // Nothing keeps the repository from garbage collection afterwards.
    let sweep = crab_coordination::GcFenceLease::acquire_sweep(
        repo.store.inner(),
        repo.layout.repo_prefix(),
        Duration::from_secs(30),
    );
    sweep.await.unwrap().release().await.unwrap();
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_lfs_lock_stops_the_next_push() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    // This push leaves its view of the active locks behind.
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let locks = LfsLockManager::lfs(repo.store.clone(), &repo.config.prefix);
    let lock = locks.lock("third", "somebody-else");
    repo.push_log.change_lfs_locks(lock).await.unwrap();
    commit(&path, "third").await;
    let rejected = git(&path, &["push", &url(&host), "main"]).await;
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(stderr.contains("locked"), "{stderr}");
    let unlock = locks.force_unlock("third");
    repo.push_log.change_lfs_locks(unlock).await.unwrap();
    success(&path, &["push", &url(&host), "main"]).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_branch_rule_binds_the_next_push() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let protect = async |version: u64, rules: Value| {
        let address = format!(
            "{}/api/repos/team/repo/settings/branch-protections",
            host.origin
        );
        let body = json!({"expected_version": version, "rules": rules});
        let request = http.put(address).json(&body);
        let request = request.header("x-crab-repository-id", repo.id.to_string());
        request.send().await.unwrap().error_for_status().unwrap();
    };
    // This push leaves a session open that still has the old rules.
    let second = commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let rule = json!({"branch": "main", "required_approvals": 1, "required_checks": []});
    protect(0, json!([rule])).await;
    commit(&path, "third").await;
    let refused = git(&path, &["push", &remote, "main"]).await;
    assert!(!refused.status.success());
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    success(&path, &["push", &remote, "HEAD:refs/heads/topic"]).await;
    protect(1, json!([])).await;
    success(&path, &["push", &remote, "main"]).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pushes_wait_for_held_branches_and_then_publish_directly() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let server = host.server.as_ref().unwrap();
    let held = fence::hold_refs(server, &repo).await.unwrap();
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    // Without the log, the origin has the push before its reply.
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(second.as_str()));
    drop(held);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_storage_may_refuse_is_published_directly() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    // The key of this branch's head has a part of 257 bytes.
    let name = format!("refs/heads/{}", "n".repeat(115));
    success(&path, &["push", &url(&host), &format!("HEAD:{name}")]).await;
    // The client hears of a refusal only if the origin answers before the reply.
    let origin = origin_tip(&requests, &repo, &name).await;
    assert_eq!(origin.as_deref(), Some(tip.as_str()));
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_that_waits_for_the_origin_leaves_room_for_other_repositories() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let server = host.server.as_ref().unwrap();
    let (repo, path) = fleet.repository(&host).await;
    while repo.maintenance_running().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A repair lets the next branch move start its pass at once.
    let repair = repo.schedule_maintenance(server, MaintenanceTrigger::Repair);
    repair.await.unwrap();
    while repo.maintenance_running().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let free = server.maintenance_admission.available_permits();
    requests.hold(LEAVES);
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    assert!(repo.maintenance_running().await);
    assert_eq!(server.maintenance_admission.available_permits(), free);
    requests.release();
    host.stop(ShutdownMode::Preserve).await;
}

/// Requests of steady pushes to one branch, before the reply and in total.
#[tokio::test(flavor = "multi_thread")]
async fn a_steady_push_leaves_its_repository_writes_to_the_worker() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let server = host.server.as_ref().unwrap();
    // Checkpoints have their own budget.
    let permits = u32::try_from(server.maintenance_admission.available_permits()).unwrap();
    let maintenance = server.maintenance_admission.clone();
    let maintenance = maintenance.acquire_many_owned(permits).await.unwrap();
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &second).await;
    let third = commit(&path, "third").await;
    requests.take();
    // Object storage answers nothing about this repository until the push has
    // its reply.
    requests.hold(REPOSITORY);
    requests.hold_reads(REPOSITORY);
    success(&path, &["push", &url(&host), "main"]).await;
    requests.release();
    wait_for_origin(&requests, &repo, "refs/heads/main", &third).await;
    let mut writes = requests.take();
    writes.retain(|(verb, path)| *verb == "PUT" && path.starts_with(REPOSITORY));
    // One leaf and one head.
    assert_eq!(writes.len(), 2, "{writes:#?}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn frequent_fetches_find_refs_without_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    // The first branch of an empty repository was published directly.
    assert!(repo.push_log.capture().is_none());
    let deadline = Instant::now() + Duration::from_secs(20);
    while repo.push_log.capture().is_none() {
        assert!(Instant::now() < deadline, "reads never opened the log");
        assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, tip);
    }
    requests.hold_reads(REFS);
    let clone = fleet.local.path().join("clone");
    let remote = url(&host);
    let args = ["clone", remote.as_str(), clone.to_str().unwrap()];
    let cloned = tokio::time::timeout(Duration::from_secs(20), success(&path, &args)).await;
    cloned.expect("a clone waited for refs from the origin");
    assert_eq!(success(&clone, &["rev-parse", "HEAD"]).await, tip);
    requests.release();
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn background_maintenance_reads_a_new_leaf_once() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let server = Arc::clone(host.server.as_ref().unwrap());
    // Only the pass below may build indexes.
    let permits = u32::try_from(server.maintenance_admission.available_permits()).unwrap();
    let maintenance = server.maintenance_admission.clone();
    let maintenance = maintenance.acquire_many_owned(permits).await.unwrap();
    let (repo, path) = fleet.repository(&host).await;
    for text in ["second", "third"] {
        let tip = commit(&path, text).await;
        success(&path, &["push", &url(&host), "main"]).await;
        wait_for_origin(&requests, &repo, "refs/heads/main", &tip).await;
    }
    requests.take();
    // Another process has no copy of the leaves that the owner uploaded.
    let store = Store::new(requests.clone()).with_target_identity([7; 32]);
    let layout = StoreLayout::with_global_prefix(
        store,
        repo.layout.repo_prefix().to_owned(),
        repo.layout.global_prefix().to_owned(),
    );
    let pass = maintenance::run(
        layout,
        Arc::new(tokio::sync::Semaphore::new(1)),
        server.cancellation.clone(),
        maintenance::Pass::BackgroundMaintenance,
        None,
        Some(maintenance::ProjectionContext {
            repository_id: repo.id,
            client: server.cells().map(|client| (*client).clone()),
            metrics: server.metrics.clone(),
            identity: repo.identity.clone(),
            runtime: Arc::clone(&server.runtime),
            options: server.options,
            probes: repo.browse_probes.clone(),
        }),
    );
    assert!(pass.await.unwrap().is_some());
    let mut leaves = requests.take();
    leaves.retain(|(verb, path)| *verb != "PUT" && path.contains(LEAVES));
    leaves.sort_unstable();
    let reads = leaves.len();
    leaves.dedup();
    assert_eq!((reads, leaves.len()), (3, 3), "{leaves:#?}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_find_the_owner_while_a_commit_waits_for_durability() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let refs = async |host: &Host| {
        let advertisement = format!("{}/info/refs?service=git-receive-pack", url(host));
        let reply = http.get(advertisement).send().await.unwrap();
        reply.error_for_status().unwrap().text().await.unwrap()
    };
    // The ingress learns who owns the repository.
    assert!(refs(&ingress).await.contains(&tip));

    // Cellar proves a commit with a write to this bucket.
    let bucket = rusqlite::Connection::open(fleet.local.path().join("cellar.sqlite")).unwrap();
    bucket.busy_timeout(Duration::from_secs(5)).unwrap();
    bucket.execute_batch("BEGIN IMMEDIATE").unwrap();
    let client = owner.cells.client.clone();
    let id = repo.id;
    let commit = tokio::spawn(async move {
        let archive = ReplaceRepositoryLifecycleInput {
            expected_version: 0,
            archived: true,
        };
        let identity = crate::app::mutation_identity().unwrap();
        let command = client.command::<ReplaceRepositoryLifecycle>(id, identity, archive);
        command.await.unwrap();
    });
    let read = || {
        let client = &owner.cells.client;
        let query = client.query::<GetRepositoryLifecycle>(id, None, ());
        tokio::time::timeout(Duration::from_millis(200), query)
    };
    let started = Instant::now();
    while read().await.is_ok() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no commit is pending"
        );
    }
    // Both answers must arrive well before the held lease renewals expire.
    let answer = async |name: &str, host: &Host| {
        let reply = tokio::time::timeout(Duration::from_secs(4), refs(host)).await;
        assert!(reply.is_ok_and(|refs| refs.contains(&tip)), "{name} waited");
    };
    tokio::join!(answer("owner", &owner), answer("ingress", &ingress));
    assert!(!commit.is_finished());

    bucket.execute_batch("ROLLBACK").unwrap();
    commit.await.unwrap();
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_nodes_catch_up_before_they_act_on_a_branch() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let other = fleet.start("other", &requests.peer()).await;
    let server = other.server.as_ref().unwrap();
    let repo = server.repositories.by_id(repo.id).unwrap();
    let tip = async || repo.ref_oid("refs/heads/main").await.unwrap().unwrap();
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    requests.hold(HEADS);
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&owner), "main"]).await;
    assert_eq!(tip().await, first);

    let mut caught_up = Box::pin(server.catch_up(&repo));
    let early = tokio::time::timeout(Duration::from_secs(1), &mut caught_up).await;
    assert!(early.is_err(), "the owner has not installed the push");
    requests.release();
    caught_up.await.unwrap();
    assert_eq!(tip().await, second);
    other.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn background_passes_visit_a_repository_on_its_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, _) = fleet.repository(&owner).await;
    let other = fleet.start("other", &requests.peer()).await;
    let mut visits = Vec::new();
    for host in [&owner, &other] {
        let server = host.server.as_ref().unwrap();
        let owned = server.owned_repositories(&mut None, 8).await;
        visits.push(owned.iter().map(|repo| repo.id).collect::<Vec<_>>());
    }
    assert_eq!(visits, [vec![repo.id], vec![]]);
    other.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_lost_a_repository_drops_its_live_view() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let proof = host.cells.client.repository_owner(repo.id).await.unwrap();
    repo.push_log.leave(proof.epoch).await.unwrap();
    assert!(repo.push_log.capture().is_some());
    repo.push_log.leave(proof.epoch + 1).await.unwrap();
    assert!(repo.push_log.capture().is_none());
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_requests_on_any_node_reach_the_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let cells = owner.server.as_ref().unwrap().cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let (_, path) = fleet.repository(&owner).await;
    let other = fleet.start("other", &requests.peer()).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let graphql = async |query: &str, variables: Value| {
        let request = http
            .post(format!("{}/api/graphql", other.origin))
            .json(&json!({"query": query, "variables": variables}));
        let reply: Value = request.send().await.unwrap().json().await.unwrap();
        assert!(reply.get("errors").is_none(), "{reply:#}");
        reply["data"].clone()
    };
    success(&path, &["checkout", "-b", "feature"]).await;
    let feature = commit(&path, "feature").await;
    requests.hold(HEADS);
    success(&path, &["push", &url(&owner), "feature"]).await;

    // `gh` asks these questions right after a push.
    let found = graphql(
        "query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) \
         { id ref(qualifiedName: \"refs/heads/feature\") { target { oid } } } }",
        json!({"owner": "team", "name": "repo"}),
    )
    .await;
    let found = &found["repository"];
    assert_eq!(found["ref"]["target"]["oid"], feature);
    // Creating a pull request leases its refs at the origin.
    requests.release();
    let created = graphql(
        "mutation($input: CreatePullRequestInput!) { createPullRequest(input: $input) \
         { pullRequest { id } } }",
        json!({"input": {
            "repositoryId": found["id"], "baseRefName": "main", "headRefName": "feature",
            "title": "Feature",
        }}),
    )
    .await;
    // Only the owner can publish a merge.
    let merged = graphql(
        "mutation($input: MergePullRequestInput!) { mergePullRequest(input: $input) \
         { pullRequest { merged } } }",
        json!({"input": {
            "pullRequestId": created["createPullRequest"]["pullRequest"]["id"],
        }}),
    )
    .await;
    assert_eq!(merged["mergePullRequest"]["pullRequest"]["merged"], true);
    assert_eq!(owner.owner_requests.load(Ordering::Relaxed), 3);
    other.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_requests_for_unknown_repositories_create_no_cell() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let unknown = Uuid::now_v7();
    let domain = cellar::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
    // No repository exists, so any Repository Cell belongs to the unknown ID.
    // A listing matches whole path components, so the class is checked here.
    let stored = async || {
        let cells = domain.run(fleet.cells.list("cells")).await.unwrap();
        let mut cells = cells.unwrap().into_iter();
        cells.any(|cell| cell.location.as_ref().starts_with("cells/Repository:"))
    };
    let id = crate::github::ids::NodeId::Repository(unknown).encode();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = http
        .post(format!("{}/api/graphql", host.origin))
        .json(&json!({
            "query": "query($id: ID!) { node(id: $id) { id } }",
            "variables": {"id": id},
        }));
    assert_eq!(request.send().await.unwrap().status(), 200);
    assert!(!stored().await);
    // Looking for the owner is what creates the Cell.
    let _ = host.cells.client.repository_owner(unknown).await;
    assert!(stored().await);
    domain.shutdown().await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_replaces_its_pull_request_branch_away_from_the_upstream_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let upstream = fleet.start("upstream", &requests).await;
    let directory = upstream.cells.client.initialize(Address::Directory);
    directory.await.unwrap();
    let (repo, path) = fleet.repository(&upstream).await;
    let host = fleet.start("fork", &requests.peer()).await;
    let fork = host.create_repository("fork").await.id;
    let catalog = host.server.as_ref().unwrap().catalog().unwrap();
    catalog.link_public_fork(repo.id, fork).await;
    let (document, _) = catalog.load().await.unwrap();
    for host in [&upstream, &host] {
        let server = host.server.as_ref().unwrap();
        server.install_catalog(document.clone()).await.unwrap();
    }
    let base = success(&path, &["rev-parse", "HEAD"]).await;
    success(&path, &["checkout", "-b", "feature"]).await;
    let head = commit(&path, "feature").await;
    let remote = format!("{}/git/team/fork.git", host.origin);
    success(&path, &["push", &remote, "main", "feature"]).await;

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = async |host: &Host, id: Uuid, route: &str, body: Value| {
        let request = http
            .post(format!("{}/api/repos/team/{route}", host.origin))
            .header("origin", &host.origin)
            .header("x-crab-repository-id", id.to_string())
            .json(&body);
        let reply = request.send().await.unwrap();
        let (status, reply) = (reply.status(), reply.text().await.unwrap());
        assert!(status.is_success(), "{route}: {status} {reply}");
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    let pull = json!({
        "request_id": Uuid::now_v7(), "title": "Feature", "body": "",
        "base_ref": "refs/heads/main", "head_ref": "refs/heads/feature",
        "head_repository": fork, "expected": {"base_oid": base, "head_oid": head},
    });
    post(&upstream, repo.id, "repo/pulls", pull).await;

    success(&path, &["checkout", "main"]).await;
    let advanced = commit(&path, "second").await;
    success(&path, &["push", &url(&upstream), "main"]).await;
    let route = "fork/upstream-pulls/1/update-branch";
    let preview = format!("{}/api/repos/team/{route}", host.origin);
    let preview: Value = http
        .get(preview)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut update = preview["update"].clone();
    // Object storage gets the new base after the push returned.
    assert_eq!(update["base_oid"], advanced);
    update["new_branch"] = json!("feature-2");
    let updated = post(&host, fork, route, update).await;
    assert_eq!(updated["pull_updated"], true, "{updated}");
    let refs = success(&path, &["ls-remote", &remote, "feature-2"]).await;
    assert_eq!(updated["commit"], refs.split_whitespace().next().unwrap());
    host.stop(ShutdownMode::Preserve).await;
    upstream.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_log_releases_its_garbage_collection_pins() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let sweep = || {
        crab_coordination::GcFenceLease::acquire_sweep(
            repo.store.inner(),
            repo.layout.repo_prefix(),
            Duration::from_secs(30),
        )
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let fence = loop {
        match sweep().await {
            Ok(fence) => break fence,
            Err(error) => assert!(Instant::now() < deadline, "{error}"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    fence.release().await.unwrap();
    // The log starts again after an idle period.
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&host), "main"]).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &third).await;
    host.stop(ShutdownMode::Preserve).await;
}
