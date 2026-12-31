//! Native pushes that the Repository Cell commits before the origin has them.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crab_git::receive_wire::MAX_COMMANDS;
use crab_lfs::LfsLockManager;
use crab_metadata::capsule_protocol::CapsuleRun;
use crab_remote::checkpoint::publish_capsule_checkpoint;
use crab_remote_git::OperationKind;
use crab_storage::{LocalBlocks, Store, StoreLayout, VerifiedReadCache};
use crab_write::capsule_protocol::{InstalledHeads, LogEntry, install_logged, open_root};
use futures_util::future::join_all;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpStream,
};
use uuid::Uuid;

use super::{Bucket, Host, HostOptions, ShutdownMode};
use crate::{
    CellDurabilityMode, RepositoryAccess, RepositoryMember,
    cells::{
        Address, OperationId,
        application::REPOSITORY_OWNER,
        catalog::{Partition, transaction::ReadView},
        repository::{
            GetRepositoryLifecycle, ReplaceRepositoryLifecycle, ReplaceRepositoryLifecycleInput,
            git_log,
        },
    },
    git::receive::fence,
    repository::{MaintenanceTrigger, Repository, maintenance},
    server::http::owner::Limits,
    storage_root::StorageRoot,
    tests::{
        git::{git, success},
        http::Harness,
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
/// What keeps garbage collection out while a log is open.
const PINS: &str = "/publication-pins/";
/// Where the validity of each personal token is read.
const TOKENS: &str = "/credential-authorities/personal-tokens/";
/// Body of a request that lists the refs.
const LIST: &str = "0014command=ls-refs\n00010000";
/// Cell operation that commits pushes.
const APPEND: u32 = git_log::Append::ID;
/// Cell operation that finds out whether an earlier attempt of a push committed.
const FIND: u32 = git_log::FindRequest::ID;
/// Cell operation that finds out whether names of repositories changed.
const NAMES: u32 = ReadView::ID;

/// Repository servers that share one Cell bucket and one object store.
struct Fleet {
    local: tempfile::TempDir,
    files: IdentityFiles,
    cells: Bucket,
    durability: CellDurabilityMode,
    options: HostOptions,
    /// Where clients sign in. Without it, each of them may do everything.
    accounts: Option<Harness>,
}

impl Fleet {
    fn new() -> Self {
        Self::with_durability(CellDurabilityMode::Bucket)
    }

    /// Hosts that share the bucket of `requests` with the accounts of their clients.
    async fn with_accounts(requests: &Requests) -> Self {
        let accounts = Harness::with_ci_key_store("push-log", requests.bucket()).await;
        Self {
            accounts: Some(accounts),
            ..Self::new()
        }
    }

    fn with_options(options: HostOptions) -> Self {
        Self {
            options,
            ..Self::new()
        }
    }

    fn with_limits(limits: Limits) -> Self {
        Self::with_options(HostOptions {
            limits,
            ..HostOptions::default()
        })
    }

    fn with_durability(durability: CellDurabilityMode) -> Self {
        let local = tempfile::tempdir().unwrap();
        let cells = Bucket::open_dev(&local.path().join("cellar.sqlite")).unwrap();
        Self {
            files: IdentityFiles::generate(),
            local,
            cells,
            durability,
            options: HostOptions::default(),
            accounts: None,
        }
    }

    async fn start(&self, name: &str, requests: &Arc<Requests>) -> Host {
        self.start_at(None, name, requests).await
    }

    /// Start a node, or start it again at the address that it had.
    async fn start_at(
        &self,
        address: Option<SocketAddr>,
        name: &str,
        requests: &Arc<Requests>,
    ) -> Host {
        // The server's own store also reuses verified reads of one bound target, and
        // keeps copies on its disk.
        let blocks = LocalBlocks::new(tempfile::tempfile().unwrap(), 64 << 20);
        let store = Store::new(requests.clone())
            .with_target_identity([7; 32])
            .with_verified_read_cache(VerifiedReadCache::new(1 << 20))
            .with_local_blocks(blocks);
        Host::configured(
            self.local.path(),
            name,
            &self.files,
            (self.cells.clone(), self.cells.clone()),
            self.durability,
            Some((
                StorageRoot::memory(store, "push-log"),
                self.accounts.as_ref().map(|accounts| (accounts, None)),
            )),
            HostOptions {
                address,
                ..self.options
            },
        )
        .await
    }

    /// Create `team/repo` and a checkout whose `main` it already has.
    async fn repository(&self, host: &Host) -> (Arc<Repository>, PathBuf) {
        let (repo, path) = self.empty_repository(host).await;
        success(&path, &["push", &url(host), "main"]).await;
        // The origin has this push in any case, so no later one shares its run.
        repo.push_log.flushed().await;
        (repo, path)
    }

    /// Create `team/repo` and a checkout with a first commit.
    async fn empty_repository(&self, host: &Host) -> (Arc<Repository>, PathBuf) {
        let record = host.create_repository("repo").await;
        let server = host.server.as_ref().unwrap();
        let path = self.local.path().join("checkout");
        std::fs::create_dir(&path).unwrap();
        success(&path, &["init", "--initial-branch=main", "."]).await;
        commit(&path, "first").await;
        (server.repositories.by_id(record.id).unwrap(), path)
    }

    /// Create `team/repo`, let Alice write to it, and issue a personal token to her.
    async fn token(&self, host: &Host) -> Token {
        let repository = host.create_repository("repo").await.id;
        let alice = RepositoryMember {
            subject: "alice-id".into(),
            name: "Alice".into(),
            access: RepositoryAccess::Write,
        };
        let catalog = host.server.as_ref().unwrap().catalog().unwrap();
        let grant = catalog.set_members("team", "repo", vec![alice], false);
        grant.await.unwrap();
        let accounts = self.accounts.as_ref().unwrap();
        let cookie = accounts.login().await;
        let session = accounts.json("/api/session", &cookie).await;
        let create = json!({
            "name": "laptop", "scopes": ["repo"], "expires_in_days": 1,
            "request_id": Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"],
        });
        let path = "/api/personal-access-tokens";
        let created = accounts.write(Method::POST, path, &cookie, create).await;
        let created: Value = created.error_for_status().unwrap().json().await.unwrap();
        let credential = &created["credential"];
        Token {
            repository,
            path: format!("{path}/{}", credential["id"].as_str().unwrap()),
            secret: credential["token"].as_str().unwrap().to_owned(),
            cookie,
        }
    }

    /// Open other Cells until a node gives up the repository's to have room for them.
    /// Then the repository is in another owner epoch.
    async fn crowd_out(&self, host: &Host, repository: Uuid) {
        let client = &host.cells.client;
        let owner = client.repository_owner(repository).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while client.repository_owner(repository).await.unwrap().epoch == owner.epoch {
            assert!(
                Instant::now() < deadline,
                "the repository's Cell stays open"
            );
            // All at once. A busy machine can take seconds to open them one by one.
            let others = 0..self.options.open_cells.unwrap();
            let others = others.map(|_| client.repository_owner(Uuid::now_v7()));
            futures_util::future::try_join_all(others).await.unwrap();
        }
    }
}

fn url(host: &Host) -> String {
    format!("{}/git/team/repo.git", host.origin)
}

/// A personal token that can write to `team/repo`.
struct Token {
    repository: Uuid,
    secret: String,
    /// Address and session that can revoke it.
    path: String,
    cookie: String,
}

impl Token {
    /// List the refs of `team/repo` with this token.
    async fn list(&self, host: &Host) -> StatusCode {
        let signed = format!("//crab:{}@", self.secret);
        let remote = url(host).replacen("//", &signed, 1);
        let refs = post(&remote, "git-upload-pack", LIST.to_owned()).await;
        refs.status()
    }
}

async fn push(path: &Path, remote: &str, updates: impl IntoIterator<Item = String>) {
    let updates = updates.into_iter().collect::<Vec<_>>();
    let mut push = vec!["push", remote];
    push.extend(updates.iter().map(String::as_str));
    success(path, &push).await;
}

/// A held origin still lets dependent pushes enter the owner's view. Keep
/// each real client alive until the test releases storage or loses the owner.
#[derive(Default)]
struct PendingPushes(Vec<tokio::task::JoinHandle<std::process::Output>>);

impl PendingPushes {
    async fn start(&mut self, repo: &Repository, path: &Path, remote: &str, updates: &[&str]) {
        let before = repo.open_ref_view().await.unwrap();
        let path = path.to_owned();
        let args = ["push", remote]
            .into_iter()
            .chain(updates.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut client = tokio::spawn(async move {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            git(&path, &args).await
        });
        let accepted = async {
            loop {
                if let Some(view) = repo.push_log.capture().unwrap()
                    && view.ref_view().unwrap().refs() != before.refs()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            output = &mut client => panic!("push finished before storage was released: {output:?}"),
            () = accepted => self.0.push(client),
            () = tokio::time::sleep(Duration::from_secs(60)) => panic!("push never entered the log"),
        }
    }

    async fn release(self, requests: &Requests) {
        assert!(self.0.iter().all(|push| !push.is_finished()));
        requests.release();
        for client in self.0 {
            let result = client.await.unwrap();
            assert!(result.status.success(), "{result:?}");
        }
    }

    async fn interrupt(self, owner: &Host) {
        owner.server.as_ref().unwrap().cancellation.cancel();
        for client in self.0 {
            assert!(!client.await.unwrap().status.success());
        }
    }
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

/// The tip of `main` once this node has taken over the repository.
async fn tip_after_takeover(path: &Path, host: &Host) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let refs = git(path, &["ls-remote", &url(host), "refs/heads/main"]).await;
        if refs.status.success() {
            let refs = String::from_utf8(refs.stdout).unwrap();
            return refs.split_whitespace().next().unwrap().to_owned();
        }
        assert!(Instant::now() < deadline, "nobody took over the repository");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn origin_tip(requests: &Requests, repo: &Repository, branch: &str) -> Option<String> {
    requests.refs(repo).await.remove(branch)
}

/// End the open session. The log doesn't take notes, so they are published directly.
async fn close_log(host: &Host, repo: &Repository, path: &Path) {
    push(path, &url(host), ["HEAD:refs/notes/builds".to_owned()]).await;
    assert!(!repo.push_log.is_open());
}

/// Wait until the log has ended, although its session stays open for the next push.
async fn wait_for_quiet_log(host: &Host, repo: &Repository) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let load = host.cells.client.query::<git_log::Load>(repo.id, None, 0);
        if load.await.unwrap().output.state.has_ended() {
            break;
        }
        assert!(Instant::now() < deadline, "the log never ended");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(repo.push_log.is_open());
}

async fn wait_for_origin(requests: &Requests, repo: &Repository, branch: &str, oid: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while origin_tip(requests, repo, branch).await.as_deref() != Some(oid) {
        assert!(Instant::now() < deadline, "the origin never showed {oid}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Keep checkpoints and their projections from running until this is dropped.
async fn pause_maintenance(host: &Host, repo: &Repository) -> tokio::sync::OwnedSemaphorePermit {
    while repo.maintenance_running().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let admission = Arc::clone(&host.server.as_ref().unwrap().maintenance_admission);
    let permits = u32::try_from(admission.available_permits()).unwrap();
    admission.acquire_many_owned(permits).await.unwrap()
}

/// Whether a pass that no reader waits for leaves current indexes.
async fn builds_indexes(host: &Host, repo: &Repository, layout: StoreLayout<Store>) -> bool {
    let server = host.server.as_ref().unwrap();
    let pass = maintenance::run(
        layout,
        Arc::new(tokio::sync::Semaphore::new(1)),
        server.cancellation.clone(),
        maintenance::Pass::BackgroundMaintenance,
        None,
        None,
        Some(maintenance::ProjectionContext {
            repository_id: repo.id,
            client: server.cells().map(|client| (*client).clone()),
            metrics: server.metrics.clone(),
            identity: repo.identity.clone(),
            runtime: Arc::clone(&server.runtime),
            options: server.options,
            probes: repo.browse_probes.clone(),
            push_log: Arc::clone(&repo.push_log),
            demand: Default::default(),
        }),
    );
    pass.await.unwrap().is_some()
}

/// Fold what the origin has into a checkpoint, however little that is.
async fn checkpoint(repo: &Repository) {
    repo.push_log.flushed().await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let published = publish_capsule_checkpoint(&repo.layout, 1, u64::MAX, &cancel);
    published.await.unwrap();
    repo.push_log.rebase().await;
}

/// Let pushes rewrite every branch, as a team does for its topic branches.
async fn allow_force_pushes(host: &Host, repo: &Repository) {
    let rule = json!({
        "id": Uuid::now_v7(), "name": "Allow rewrites", "target": "branch",
        "enforcement": "active", "include": ["**"], "exclude": [], "force_pushes": "allow",
        "restrict_creations": false, "restrict_deletions": false,
        "require_pull_request": false, "required_approvals": 0,
        "required_code_owner_reviews": false, "required_checks": [], "required_integrations": [],
    });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = http
        .put(format!("{}/api/repos/team/repo/rulesets", host.origin))
        .header("x-crab-repository-id", repo.id.to_string())
        .json(&json!({"expected_version": 0, "rulesets": [rule]}));
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert!(status.is_success(), "{status}: {body}");
}

/// Let only pull requests with an approval change these branches.
async fn protect(host: &Host, repo: &Repository, version: u64, branches: &[&str]) {
    let rules = branches
        .iter()
        .map(|branch| json!({"branch": branch, "required_approvals": 1, "required_checks": []}));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = http
        .put(format!(
            "{}/api/repos/team/repo/settings/branch-protections",
            host.origin
        ))
        .header("x-crab-repository-id", repo.id.to_string())
        .json(&json!({"expected_version": version, "rules": rules.collect::<Vec<_>>()}));
    request.send().await.unwrap().error_for_status().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_is_readable_before_the_origin_has_it() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    // A later push builds on one that the origin still lacks.
    let third = commit(&path, "third").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;

    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, third);
    let clone = fleet.local.path().join("clone");
    let clone_path = clone.to_str().unwrap();
    success(&path, &["clone", &url(&host), clone_path]).await;
    assert_eq!(success(&clone, &["rev-parse", "HEAD~1"]).await, second);
    success(&clone, &["fsck", "--strict"]).await;
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(first.as_str()));

    pending.release(&requests).await;
    assert_eq!(
        origin_tip(&requests, &repo, "refs/heads/main").await,
        Some(third)
    );
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_owner_installs_pushes_that_a_lost_owner_accepted() {
    lose_owner(Fleet::new()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_only_nodes_have_survives_its_owner() {
    lose_owner(Fleet::with_durability(CellDurabilityMode::Fleet)).await;
}

async fn lose_owner(fleet: Fleet) {
    let requests = Arc::new(Requests::default());
    let first = fleet.start("lost-owner", &requests).await;
    // An owner copies its commits to two other nodes if there are any.
    let follower = match fleet.durability {
        CellDurabilityMode::Fleet => Some(fleet.start("follower", &requests.peer()).await),
        CellDurabilityMode::Bucket => None,
        CellDurabilityMode::Quorum => unreachable!("Quorum needs a provisioned voter set"),
    };
    let (repo, path) = fleet.repository(&first).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    commit(&path, "second").await;
    pending.start(&repo, &path, &url(&first), &["main"]).await;
    let third = commit(&path, "third").await;
    pending.start(&repo, &path, &url(&first), &["main"]).await;

    // This owner never drains its worker, which stays blocked in an upload.
    let other = requests.peer();
    let second = fleet.start("next-owner", &other).await;
    pending.interrupt(&first).await;
    if follower.is_some() {
        // Only the follower can tell what this owner accepted last.
        first.crash().await;
    } else {
        first.stop(ShutdownMode::Handoff).await;
    }
    assert_eq!(tip_after_takeover(&path, &second).await, third);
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
    if let Some(follower) = follower {
        follower.stop(ShutdownMode::Preserve).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_that_crash_together_recover_each_others_pushes() {
    let fleet = Fleet::with_durability(CellDurabilityMode::Fleet);
    let requests = Arc::new(Requests::default());
    let start = async |index: usize, address: Option<SocketAddr>, requests: &Arc<Requests>| {
        let name = format!("node-{index}");
        fleet.start_at(address, &name, requests).await
    };
    let owner = start(0, None, &requests).await;
    let hosts = join_all([1, 2].map(async |index| start(index, None, &requests.peer()).await));
    let hosts = std::iter::once(owner)
        .chain(hosts.await)
        .collect::<Vec<_>>();
    let (repo, path) = fleet.repository(&hosts[0]).await;
    let mut first = success(&path, &["rev-parse", "HEAD"]).await;
    // Once other nodes acknowledge its pushes, the owner cannot recover alone.
    let domain = cellule::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
    let needs_others = async || {
        let lease = domain.run(fleet.cells.get("nodes/node-0.json")).await;
        let lease = lease.unwrap().unwrap().unwrap();
        let lease: Value = serde_json::from_slice(&lease.0).unwrap();
        lease["log"]["may_have_fleet_acks"] == true
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut pushes = 0;
    while !needs_others().await {
        assert!(Instant::now() < deadline, "no other node confirmed a push");
        pushes += 1;
        first = commit(&path, &format!("earlier-{pushes}")).await;
        success(&path, &["push", &url(&hosts[0]), "main"]).await;
    }
    wait_for_origin(&requests, &repo, "refs/heads/main", &first).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending
        .start(&repo, &path, &url(&hosts[0]), &["main"])
        .await;
    pending.interrupt(&hosts[0]).await;

    let addresses = hosts.iter().map(|host| host.address).collect::<Vec<_>>();
    join_all(hosts.into_iter().map(Host::crash)).await;
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(first.as_str()));
    let other = requests.peer();
    let addresses = addresses.into_iter().enumerate();
    let hosts = addresses.map(async |(index, address)| start(index, Some(address), &other).await);
    let hosts = join_all(hosts).await;
    for host in &hosts {
        assert_eq!(tip_after_takeover(&path, host).await, second);
    }
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&hosts[2]), "main"]).await;
    wait_for_origin(&other, &repo, "refs/heads/main", &third).await;
    requests.release();
    join_all(
        hosts
            .into_iter()
            .map(|host| host.stop(ShutdownMode::Preserve)),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_request_reads_the_origin_while_it_lacks_pushes_of_a_lost_session() {
    let mut fleet = Fleet::new();
    fleet.options.open_cells = Some(8);
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    requests.refuse(LEAVES);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    let owner = host.cells.client.repository_owner(repo.id).await.unwrap();
    fleet.crowd_out(&host, repo.id).await;

    // A new request finds the next epoch and cannot recover the push yet. One that
    // began before has no session left.
    let shown = git(&path, &["ls-remote", &url(&host)]).await;
    assert!(!shown.status.success());
    let tip = async || repo.ref_oid("refs/heads/main").await;
    assert!(matches!(tip().await, Err(crate::Error::RepositoryOwner(_))));
    repo.push_log.caught_up(owner.epoch);
    assert!(tip().await.is_err());

    for push in pending.0 {
        assert!(!push.await.unwrap().status.success());
    }
    requests.release();
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(second.as_str()));
    assert_eq!(tip().await.unwrap(), Some(second));
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&host), "main"]).await;
    assert_eq!(tip().await.unwrap(), Some(third));
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_continues_from_a_head_on_any_page_of_the_log() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("lost-owner", &requests).await;
    let (repo, path) = fleet.repository(&first).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    let mut tip = String::new();
    for index in 0..5_u8 {
        // Two of these make up a page.
        let mut content = vec![0; 300 * 1024];
        let mut seed = blake3::Hasher::new();
        seed.update(&[index]).finalize_xof().fill(&mut content);
        std::fs::write(path.join("large"), content).unwrap();
        tip = commit(&path, &format!("push-{index}")).await;
        pending.start(&repo, &path, &url(&first), &["main"]).await;
    }
    // The lost owner wrote its newest head and stopped before it told the log.
    let mut entries = Vec::new();
    let mut pages = 0;
    let mut after = 0;
    loop {
        let client = &first.cells.client;
        let query = client.query::<git_log::Load>(repo.id, None, after);
        let page = query.await.unwrap().output;
        let Some((last, ..)) = page.entries.last() else {
            break;
        };
        after = *last;
        pages += 1;
        for (_, entry, leaf) in page.entries {
            let leaf = leaf.unwrap().unpack(&entry.accepted.leaf).unwrap();
            entries.push((entry.accepted, CapsuleRun::decode(leaf).unwrap()));
        }
    }
    assert!(pages > 1);
    let origin = StoreLayout::with_global_prefix(
        requests.bucket(),
        repo.layout.repo_prefix().to_owned(),
        repo.layout.global_prefix().to_owned(),
    );
    let root = open_root(&origin).await.unwrap();
    let entries: Vec<_> = entries
        .iter()
        .map(|(accepted, leaf)| LogEntry {
            accepted,
            leaf: Some(leaf),
        })
        .collect();
    let mut installed = InstalledHeads::default();
    let (root, limit) = (root.record().root(), Default::default());
    install_logged(&origin, root, &entries, &mut installed, &limit)
        .await
        .unwrap();

    let other = requests.peer();
    let second = fleet.start("next-owner", &other).await;
    pending.interrupt(&first).await;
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
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    // The log takes only branches and tags. Notes need that head at the origin.
    let remote = url(&host);
    let notes = ["push", remote.as_str(), "HEAD:refs/notes/builds"];
    let notes = success(&path, &notes);
    tokio::pin!(notes);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut notes).await;
    assert!(early.is_err());
    pending.release(&requests).await;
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
    let (repo, path) = fleet.repository(&host).await;
    let other = fleet.local.path().join("other");
    success(&path, &["clone", &url(&host), other.to_str().unwrap()]).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    commit(&other, "conflicting").await;
    let rejected = git(&other, &["push", &url(&host), "main"]).await;
    assert!(!rejected.status.success());
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    pending.release(&requests).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_lost_a_race_is_refused_without_a_search_for_an_earlier_one() {
    let fleet = Fleet::new();
    let host = fleet.start("owner", &Arc::default()).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    let late = commit(&path, "late").await;
    let pack = git(&path, &["pack-objects", "--stdout", "--all"]).await;
    // Another client listed the same tip and is faster.
    success(&path, &["reset", "--hard", &first]).await;
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let cells = host.server.as_ref().unwrap().cells().unwrap();
    let before = cells.sent().len();
    let command = format!("{first} {late} refs/heads/main\0report-status");
    let mut body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
    body.extend(pack.stdout);
    let report = post(&remote, "git-receive-pack", body).await.text().await;
    assert!(report.unwrap().contains("ng refs/heads/main"));
    // No earlier attempt can have published a commit that is unknown here.
    let sent = cells.sent().split_off(before);
    assert!(sent.iter().all(|sent| sent.operation != FIND));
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
    let mut pending = PendingPushes::default();
    let create = ["HEAD:refs/heads/topic", "HEAD:refs/heads/old", "v1"];
    pending.start(&repo, &path, &remote, &create).await;
    let second = commit(&path, "second").await;
    let mixed = ["main", "HEAD:refs/heads/topic", ":refs/heads/old"];
    pending.start(&repo, &path, &remote, &mixed).await;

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

    pending.release(&requests).await;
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
async fn the_deletion_of_a_missing_ref_succeeds_only_while_it_is_missing() {
    let fleet = Fleet::new();
    let host = fleet.start("owner", &Arc::default()).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let again = git(&path, &["push", &remote, ":refs/heads/gone"]).await;
    let shown = String::from_utf8_lossy(&again.stderr);
    assert!(again.status.success(), "{shown}");
    assert!(shown.contains("warning: deleting a non-existent ref"));
    let second = commit(&path, "second").await;
    success(&path, &["push", &remote, ":refs/heads/gone", "main"]).await;
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    // Another client can create the ref after this one listed them.
    let zero = "0".repeat(40);
    let command = format!("{zero} {zero} refs/heads/main\0report-status");
    let body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
    let report = post(&remote, "git-receive-pack", body).await.text().await;
    assert!(report.unwrap().contains("ng refs/heads/main ref exists"));
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_notices_that_a_ref_it_found_missing_is_being_created() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let first = remote_tip(&path, &host, "refs/heads/main").await;
    commit(&path, "second").await;
    // The log leaves a branch with such a long name to the direct path.
    let name = format!("refs/heads/{}", "n".repeat(120));
    let (creation, deletion) = (format!("HEAD:{name}"), format!(":{name}"));

    requests.take();
    requests.hold(LEAVES);
    let creation = push(&path, &remote, [creation]);
    let update = async {
        requests.arrival("PUT", LEAVES).await;
        let update = ["push", &remote, &deletion, "main"];
        let released = async {
            // By now the update waits for the creation to end.
            tokio::time::sleep(Duration::from_secs(1)).await;
            requests.release();
        };
        tokio::join!(git(&path, &update), released).0
    };
    let (_, update) = tokio::join!(creation, update);
    assert!(!update.status.success());
    assert!(String::from_utf8_lossy(&update.stderr).contains("ref exists"));
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, first);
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
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let topic = "refs/heads/topic";
    let zero = "0".repeat(40);
    let delete = async |old: &str, capabilities: &str| {
        let command = format!("{old} {zero} {topic}\0{capabilities}");
        let command = format!("{:04x}{command}0000", command.len() + 4);
        let response = post(&remote, "git-receive-pack", command).await;
        response.error_for_status().unwrap().text().await.unwrap()
    };
    // Neither a receipt nor an absent ref in the live view proves installation.
    for (old, capabilities) in [(&tip, "report-status"), (&zero, "")] {
        success(&path, &["push", &remote, "HEAD:refs/heads/topic"]).await;
        requests.take();
        requests.hold(HEADS);
        let first = delete(&tip, capabilities);
        tokio::pin!(first);
        tokio::select! {
            report = &mut first => panic!("early deletion: {report}"),
            _ = requests.arrival("PUT", HEADS) => {}
        }
        assert_eq!(
            origin_tip(&requests, &repo, topic).await.as_ref(),
            Some(&tip)
        );
        let repeated = delete(old, capabilities);
        tokio::pin!(repeated);
        tokio::select! {
            report = &mut first => panic!("early deletion: {report}"),
            report = &mut repeated => panic!("early replay: {report}"),
            () = repo.push_log.wait_for_settlement() => {}
        }
        requests.release();
        let (first, repeated) = tokio::join!(first, repeated);
        for report in [first, repeated] {
            if capabilities.is_empty() {
                assert!(report.is_empty(), "{report}");
            } else {
                assert!(report.contains("ok refs/heads/topic"), "{report}");
            }
        }
        assert_eq!(origin_tip(&requests, &repo, topic).await, None);
    }

    // Git sends the same bytes for every creation at a commit the server has.
    for _ in 0..3 {
        success(&path, &["push", &remote, "HEAD:refs/heads/topic"]).await;
        assert_eq!(remote_tip(&path, &host, topic).await, tip);
        // A client that lost the first reply sends the deletion again.
        for _ in 0..2 {
            let report = delete(&tip, "report-status").await;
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
    let (repo, path) = fleet.repository(&first).await;
    let notes = "refs/notes/builds";
    let refspec = format!("HEAD:{notes}");
    success(&path, &["push", &url(&first), &refspec]).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let packet = |line: &str| format!("{:04x}{line}", line.len() + 4);

    // The log takes only branches and tags. This deletion waits for them.
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending.start(&repo, &path, &url(&first), &["main"]).await;
    let zero = "0".repeat(40);
    let command = format!("{tip} {zero} {notes}\0report-status side-band-64k");
    let command = packet(&command) + "0000";
    let reply = post(&url(&first), "git-receive-pack", command).await;
    pending.release(&requests).await;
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
        let reply = post(&url(&next), "git-upload-pack", command).await;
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
async fn a_push_sees_the_locks_that_another_owner_added() {
    let mut fleet = Fleet::new();
    fleet.options.open_cells = Some(8);
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    // This push leaves its view of the active locks behind.
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let locks = LfsLockManager::lfs(repo.store.clone(), &repo.config.prefix);
    locks.lock("third", "somebody-else").await.unwrap();
    fleet.crowd_out(&host, repo.id).await;
    commit(&path, "third").await;
    let rejected = git(&path, &["push", &url(&host), "main"]).await;
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(stderr.contains("locked"), "{stderr}");
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_branch_rule_binds_the_next_push() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    // This push leaves a session open that still has the old rules.
    let second = commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    protect(&host, &repo, 0, &["main"]).await;
    commit(&path, "third").await;
    let refused = git(&path, &["push", &remote, "main"]).await;
    assert!(!refused.status.success());
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, second);
    success(&path, &["push", &remote, "HEAD:refs/heads/topic"]).await;
    protect(&host, &repo, 1, &[]).await;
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
async fn a_push_that_finds_no_memory_is_published_directly() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let full = host.server.as_ref().unwrap().leaf_memory.fill();
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&host), "main"]).await;
    assert!(!repo.push_log.is_open());
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(third.as_str()));
    // The log takes pushes again once there is room.
    drop(full);
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    let fourth = commit(&path, "fourth").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, fourth);
    pending.release(&requests).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_session_keeps_no_memory_of_its_pushes() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let memory = &host.server.as_ref().unwrap().leaf_memory;
    let room = memory.fill().num_permits();
    // Each push reads what the one before it brought, and caches some of that.
    for text in ["second", "third", "fourth"] {
        commit(&path, text).await;
        success(&path, &["push", &url(&host), "main"]).await;
    }
    close_log(&host, &repo, &path).await;
    repo.forget_listed();
    let deadline = Instant::now() + Duration::from_secs(60);
    while memory.fill().num_permits() < room {
        assert!(Instant::now() < deadline, "something keeps accepted pushes");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_full_of_large_pushes_takes_the_next_one_directly() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    let prepare_large = async |number: usize| {
        // The owner stores leaves above 1 MiB itself.
        let bytes = (0..=1 << 20).map(|_| rand::random::<u8>());
        std::fs::write(path.join("large"), bytes.collect::<Vec<_>>()).unwrap();
        commit(&path, &format!("push-{number}")).await
    };
    for number in 0..24 {
        prepare_large(number).await;
        success(&path, &["push", &url(&host), "main"]).await;
    }
    assert!(repo.push_log.is_open());
    let last = prepare_large(24).await;
    success(&path, &["push", &url(&host), "main"]).await;
    assert!(!repo.push_log.is_open());
    let origin = origin_tip(&requests, &repo, "refs/heads/main").await;
    assert_eq!(origin.as_deref(), Some(last.as_str()));
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &url(&host), clone.to_str().unwrap()]).await;
    assert_eq!(success(&clone, &["rev-parse", "HEAD"]).await, last);
    success(&clone, &["fsck", "--strict"]).await;
    drop(maintenance);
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
async fn one_push_can_create_move_and_delete_every_branch_that_it_can_name() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let names = (2..MAX_COMMANDS).map(|number| format!("refs/heads/team/{number}"));
    let names = names.collect::<Vec<_>>();
    // The log takes only branches and tags, so these make the pushes direct.
    let notes = ["refs/notes/first", "refs/notes/second"].map(str::to_owned);
    let push_all = async |source: &str, notes: &[String]| {
        let names = names.iter().chain(notes);
        let updates = names.map(|name| format!("{source}:{name}"));
        push(&path, &url(&host), updates).await;
    };
    push_all("HEAD", &notes[..1]).await;
    let second = commit(&path, "second").await;
    push_all("HEAD", &notes[1..]).await;
    let moved = requests.refs(&repo).await;
    assert!(names.iter().all(|name| moved.get(name) == Some(&second)));
    push_all("", &notes).await;
    let left = requests.refs(&repo).await.into_keys();
    assert_eq!(left.collect::<Vec<_>>(), ["refs/heads/main"]);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_with_the_maximum_ref_count_waits_for_activation() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let names = (0..MAX_COMMANDS).map(|number| format!("refs/heads/team/{number}"));
    let names = names.collect::<Vec<_>>();
    let tip = commit(&path, "second").await;
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    let updates = names
        .iter()
        .map(|name| format!("HEAD:{name}"))
        .collect::<Vec<_>>();
    let updates = updates.iter().map(String::as_str).collect::<Vec<_>>();
    pending.start(&repo, &path, &url(&host), &updates).await;
    let listed = success(&path, &["ls-remote", &url(&host), "refs/heads/team/*"]).await;
    assert_eq!(
        listed.lines().filter(|line| line.starts_with(&tip)).count(),
        MAX_COMMANDS
    );
    pending.release(&requests).await;

    // The refs of one push become visible together.
    let shown = requests.refs(&repo).await;
    assert!(names.iter().all(|name| shown.get(name) == Some(&tip)));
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
    let mut pending = PendingPushes::default();
    commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !repo.maintenance_running().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.maintenance_admission.available_permits(), free);
    pending.release(&requests).await;
    host.stop(ShutdownMode::Preserve).await;
}

/// Requests of steady pushes to one branch, before the reply and in total.
#[tokio::test(flavor = "multi_thread")]
async fn a_steady_push_leaves_its_repository_writes_to_the_worker() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    // Checkpoints have their own budget.
    let maintenance = pause_maintenance(&host, &repo).await;
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &second).await;
    let third = commit(&path, "third").await;
    requests.take();
    // Installation supplies the proof without a read back from storage.
    requests.hold_reads(REPOSITORY);
    success(&path, &["push", &url(&host), "main"]).await;
    requests.release();
    assert_eq!(
        origin_tip(&requests, &repo, "refs/heads/main").await,
        Some(third)
    );
    let mut writes = requests.take();
    writes.retain(|(verb, path)| *verb == "PUT" && path.starts_with(REPOSITORY));
    // One leaf and one head.
    assert_eq!(writes.len(), 2, "{writes:#?}");

    // Pushes that arrive while the worker writes share the next run and head.
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    let fourth = commit(&path, "fourth").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    requests.arrival("PUT", LEAVES).await;
    let mut last = fourth;
    for text in ["fifth", "sixth", "seventh", "eighth"] {
        last = commit(&path, text).await;
        pending.start(&repo, &path, &url(&host), &["main"]).await;
    }
    requests.take();
    pending.release(&requests).await;
    assert_eq!(
        origin_tip(&requests, &repo, "refs/heads/main").await,
        Some(last)
    );
    let mut writes = requests.take();
    writes.retain(|(verb, path)| *verb == "PUT" && path.starts_with(REPOSITORY));
    // The head of the held push, then one run and one head for four more.
    assert_eq!(writes.len(), 3, "{writes:#?}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// Bytes that the latest push of a branch stores, however the origin groups them.
async fn last_leaf(repo: &Repository, branch: &str) -> u64 {
    let refs = repo.push_log.capture().unwrap().unwrap();
    let head = refs.committed_ref_head(branch).unwrap().unwrap();
    let runs = head.visible(&BTreeSet::new()).frontier();
    runs.last().unwrap().size()
}

/// Replace `main` by a first commit with `files` files and `commits` small ones after it.
fn import_history(path: &Path, files: usize, commits: usize) {
    let commit = |stream: &mut String, second: usize| {
        let written = format!("Crab Test <crab@example.invalid> {second} +0000");
        let header = format!("commit refs/heads/main\ncommitter {written}\ndata 4\nstep\n");
        stream.push_str(&header);
    };
    let file = |stream: &mut String, name: String| {
        let change = format!("M 100644 inline {name}\ndata {}\n{name}\n", name.len());
        stream.push_str(&change);
    };
    let mut stream = String::new();
    commit(&mut stream, 1);
    (0..files).for_each(|number| file(&mut stream, format!("d{}/f{number}", number / 100)));
    for number in 0..commits {
        commit(&mut stream, number + 2);
        file(&mut stream, format!("changes/{number}"));
    }
    let mut import = std::process::Command::new("git")
        .args(["fast-import", "--quiet", "--force"])
        .current_dir(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = import.stdin.take().unwrap();
    input.write_all(stream.as_bytes()).unwrap();
    drop(input);
    assert!(import.wait().unwrap().success());
}

/// It asks for small parts of old metadata and objects, one after the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_finds_what_it_builds_on_at_its_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.empty_repository(&host).await;
    import_history(&path, 1_500, 600);
    push(&path, &url(&host), ["main".to_owned()]).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    checkpoint(&repo).await;
    success(&path, &["reset", "--hard"]).await;
    std::fs::write(path.join("d3/f300"), "changed").unwrap();
    success(&path, &["commit", "--all", "-m", "change"]).await;
    requests.take();
    push(&path, &url(&host), ["main".to_owned()]).await;
    let mut reads = requests.take();
    let is_immutable = |path: &str| path.starts_with(REPOSITORY) && !path.starts_with(REFS);
    reads.retain(|(verb, path)| *verb == "GET" && is_immutable(path));
    assert!(reads.is_empty(), "{reads:#?}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// Every ref must reach exactly the objects that Git finds from its tip.
async fn assert_closures(host: &Host, repo: &Repository, path: &Path) {
    let server = host.server.as_ref().unwrap();
    let view = repo.open_git_view(server).await.unwrap();
    let closures = view.git_visibility_index().await.unwrap().ref_closures();
    for (name, tip) in view.refs() {
        let args = ["rev-list", "--objects", "--no-object-names", tip];
        let objects = success(path, &args).await;
        let objects = objects.lines().map(str::to_owned).collect::<BTreeSet<_>>();
        assert!(closures[name].iter().eq(&objects), "{name}");
    }
    assert_eq!(closures.len(), view.refs().len());
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_from_commits_inside_the_first_push_store_only_what_they_change() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("first-owner", &requests).await;
    let server = first.server.as_ref().unwrap();
    let (repo, path) = fleet.empty_repository(&first).await;
    let maintenance = pause_maintenance(&first, &repo).await;
    import_history(&path, 1_500, 600);
    push(&path, &url(&first), ["main".to_owned()]).await;
    let objects = ["rev-list", "--objects", "--no-object-names", "main"];
    let objects = success(&path, &objects).await.lines().count() as u64;

    let mut leaves = Vec::new();
    let mut branch = async |host: &Host, repo: &Repository, behind: usize| {
        let name = format!("from-{behind}");
        let start = format!("main~{behind}");
        let switch = ["switch", "--discard-changes", "--create", &name, &start];
        success(&path, &switch).await;
        commit(&path, &name).await;
        push(&path, &url(host), [name.clone()]).await;
        let leaf = last_leaf(repo, &format!("refs/heads/{name}")).await;
        leaves.push((behind, leaf));
    };
    for behind in [5, 100] {
        branch(&first, &repo, behind).await;
    }
    drop(maintenance);
    let repair = repo.schedule_maintenance(server, MaintenanceTrigger::Repair);
    repair.await.unwrap();
    while repo.maintenance_running().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for behind in [6, 101] {
        branch(&first, &repo, behind).await;
    }
    // This owner knows what every commit added. The next one has only the older tips
    // that the checkpoint tells.
    assert!(server.histories.of(&repo.identity).is_some());
    let next = fleet.start("next-owner", &requests.peer()).await;
    first.stop(ShutdownMode::Handoff).await;
    let server = next.server.as_ref().unwrap();
    let repo = server.repositories.by_id(repo.id).unwrap();
    for behind in [7, 102] {
        branch(&next, &repo, behind).await;
    }
    // A list of every object would take 20 bytes for each. A leaf names the few that
    // each commit behind changed, next to the parts that every leaf has.
    let is_small = |bytes: u64| bytes * 3 < objects * 20;
    assert!(
        leaves.iter().all(|(_, bytes)| is_small(*bytes)),
        "{leaves:?} for {objects} objects"
    );
    assert_closures(&next, &repo, &path).await;
    let clone = fleet.local.path().join("clone");
    let args = ["clone", "--mirror", &url(&next), clone.to_str().unwrap()];
    success(&path, &args).await;
    success(&clone, &["fsck", "--strict"]).await;
    next.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_and_rewritten_branches_store_only_what_they_change() {
    /// Far below the list of every object, which takes 20 bytes for each.
    const SMALL: u64 = 12 * 1024;
    const FILES: usize = 1_500;
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    allow_force_pushes(&host, &repo).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    for file in 0..FILES {
        let directory = path.join(format!("d{}", file / 100));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(format!("f{file}")), file.to_string()).unwrap();
    }
    let push = async |refspec: &str| success(&path, &["push", &remote, refspec]).await;
    let base = commit(&path, "base").await;
    push("main").await;
    // The history of a branch is known from the first push after a complete one.
    let mut tips = vec![base];
    for text in ["second", "third", "fourth"] {
        tips.push(commit(&path, text).await);
        push("main").await;
    }

    let mut leaves = Vec::new();
    let mut pushed = async |what: &str, branch: &str, refspec: &str| {
        push(refspec).await;
        let bytes = last_leaf(&repo, &format!("refs/{branch}")).await;
        leaves.push((what.to_owned(), bytes));
    };
    pushed("same tip", "heads/same", "HEAD:refs/heads/same").await;
    let older = format!("{}:refs/heads/older", tips[1]);
    pushed("older commit", "heads/older", &older).await;
    let tag = format!("{}:refs/tags/v1", tips[2]);
    pushed("tag of an older commit", "tags/v1", &tag).await;
    success(&path, &["switch", "-c", "feature"]).await;
    commit(&path, "feature").await;
    pushed("new branch", "heads/feature", "feature").await;
    success(&path, &["commit", "--amend", "-m", "amended"]).await;
    pushed("amend", "heads/feature", "+feature").await;
    success(&path, &["switch", "main"]).await;
    commit(&path, "fifth").await;
    push("main").await;
    success(&path, &["rebase", "main", "feature"]).await;
    pushed("rebase", "heads/feature", "+feature").await;
    success(&path, &["merge", "--no-ff", "-m", "merge", &tips[1]]).await;
    success(&path, &["switch", "main"]).await;
    success(&path, &["merge", "--no-ff", "-m", "merge", "feature"]).await;
    pushed("merge", "heads/main", "main").await;
    assert!(leaves.iter().all(|(_, bytes)| *bytes < SMALL), "{leaves:?}");
    assert_closures(&host, &repo, &path).await;

    // A checkpoint folds these closures, and later branches build on it.
    checkpoint(&repo).await;
    success(&path, &["switch", "-c", "later", &tips[3]]).await;
    commit(&path, "later").await;
    push("later").await;
    assert_closures(&host, &repo, &path).await;
    let clone = fleet.local.path().join("clone");
    let args = ["clone", "--mirror", &remote, clone.to_str().unwrap()];
    success(&path, &args).await;
    success(&clone, &["fsck", "--strict"]).await;
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tags_of_one_push_share_their_history_and_leave_their_writes_to_the_worker() {
    const TAGS: usize = 60;
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    let maintenance = pause_maintenance(&host, &repo).await;
    for number in 0..TAGS {
        commit(&path, &format!("file-{number}")).await;
        success(&path, &["tag", &format!("v{number}")]).await;
    }
    let before = requests.refs(&repo).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    pending
        .start(&repo, &path, &remote, &["main", "--tags"])
        .await;
    // The owner sees all tags before the origin has the push.
    assert_eq!(requests.refs(&repo).await, before);
    let clone = fleet.local.path().join("clone");
    let args = ["clone", "--mirror", &remote, clone.to_str().unwrap()];
    success(&path, &args).await;
    success(&clone, &["fsck", "--strict"]).await;
    let refs = success(&clone, &["for-each-ref"]).await;
    assert_eq!(refs, success(&path, &["for-each-ref"]).await);
    assert_closures(&host, &repo, &path).await;

    pending.release(&requests).await;
    repo.push_log.flushed().await;
    let origin = requests.refs(&repo).await;
    assert_eq!(origin.len(), 1 + TAGS);
    // The branch lists its 180 new objects, the first tag those that the branch has
    // beyond it, and each other tag little more than its commit. Listing the history of
    // every tag would take more than 5,000 names.
    let view = repo.open_view().await.unwrap();
    let evidence = view
        .capsules()
        .iter()
        .filter_map(|capsule| capsule.visibility_delta().unwrap());
    let listed = evidence
        .flat_map(|evidence| evidence.edits().clone().into_values())
        .map(|edit| edit.added.len() + edit.removed.len())
        .sum::<usize>();
    assert!(listed < 1_000, "{listed}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_branch_follows_the_branch_that_it_builds_on() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let other = fleet.local.path().join("other");
    success(&path, &["clone", &remote, other.to_str().unwrap()]).await;
    // A quick push starts over while `main` waits for it, a slow one without `main`.
    for (round, delay) in [0, 700].into_iter().enumerate() {
        let branch = format!("feature-{round}");
        success(&path, &["switch", "-c", &branch]).await;
        let feature = commit(&path, &branch).await;
        // The push builds on the tip of `main`, and then cannot enter the log.
        let held = repo.push_log.hold(&format!("refs/heads/{branch}")).await;
        let args = ["push", &remote, &branch];
        let push = success(&path, &args);
        let moved = async {
            // This guard holds the other one.
            while Arc::strong_count(tokio::sync::OwnedRwLockWriteGuard::rwlock(&held)) < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let next = commit(&other, &format!("main-{round}")).await;
            success(&other, &["push", &remote, "main"]).await;
            tokio::time::sleep(Duration::from_millis(delay)).await;
            drop(held);
            next
        };
        let (_, main) = tokio::join!(push, moved);
        let tip = async |branch: &str| remote_tip(&path, &host, branch).await;
        assert_eq!(tip("refs/heads/main").await, main);
        assert_eq!(tip(&format!("refs/heads/{branch}")).await, feature);
        success(&path, &["fetch", &remote, "main"]).await;
        assert_closures(&host, &repo, &path).await;
        // The next round builds on the tip that `main` has by now.
        success(&path, &["reset", "--hard", "FETCH_HEAD"]).await;
    }
    repo.push_log.flushed().await;
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &remote, clone.to_str().unwrap()]).await;
    success(&clone, &["fsck", "--strict"]).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_owner_installs_branches_whose_base_moved_or_went_away() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let first = fleet.start("lost-owner", &requests).await;
    let (repo, path) = fleet.repository(&first).await;
    let remote = url(&first);
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    // `feature` builds on `main`, which moves on before the origin has either.
    success(&path, &["switch", "-c", "feature"]).await;
    commit(&path, "feature").await;
    pending.start(&repo, &path, &remote, &["feature"]).await;
    success(&path, &["switch", "main"]).await;
    let main = commit(&path, "third").await;
    pending.start(&repo, &path, &remote, &["main"]).await;
    // A rename builds on the branch that it deletes, and `topic` on the new name.
    pending
        .start(
            &repo,
            &path,
            &remote,
            &["feature:refs/heads/renamed", ":refs/heads/feature"],
        )
        .await;
    success(&path, &["switch", "-c", "topic", "feature"]).await;
    let topic = commit(&path, "topic").await;
    pending.start(&repo, &path, &remote, &["topic"]).await;
    pending
        .start(&repo, &path, &remote, &[":refs/heads/renamed"])
        .await;

    let other = requests.peer();
    let second = fleet.start("next-owner", &other).await;
    pending.interrupt(&first).await;
    first.stop(ShutdownMode::Handoff).await;
    // Recovery finishes before this read, so the origin alone proves the pushes.
    assert_eq!(remote_tip(&path, &second, "refs/heads/topic").await, topic);
    let server = second.server.as_ref().unwrap();
    let repo = server.repositories.by_id(repo.id).unwrap();
    let refs = [("refs/heads/main", main), ("refs/heads/topic", topic)];
    let refs = BTreeMap::from(refs.map(|(name, oid)| (name.to_owned(), oid)));
    assert_eq!(other.refs(&repo).await, refs);
    assert_closures(&second, &repo, &path).await;
    let clone = fleet.local.path().join("clone");
    let args = ["clone", "--mirror", &url(&second), clone.to_str().unwrap()];
    success(&path, &args).await;
    success(&clone, &["fsck", "--strict"]).await;
    requests.release();
    second.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_from_a_busy_branch_keep_their_exact_history() {
    const WRITERS: usize = 4;
    const ROUNDS: usize = 5;
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    allow_force_pushes(&host, &repo).await;
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let writer = async |index: usize| {
        let clone = fleet.local.path().join(format!("writer-{index}"));
        success(&path, &["clone", &remote, clone.to_str().unwrap()]).await;
        for round in 0..ROUNDS {
            if index == 0 {
                // Everyone else builds on a branch that keeps moving.
                for part in 0..3 {
                    commit(&clone, &format!("main-{round}-{part}")).await;
                    success(&clone, &["push", &remote, "main"]).await;
                }
                continue;
            }
            success(&clone, &["fetch", &remote, "main"]).await;
            success(&clone, &["switch", "--detach", "FETCH_HEAD"]).await;
            let branch = format!("HEAD:refs/heads/writer-{index}-{round}");
            commit(&clone, &format!("writer-{index}-{round}")).await;
            success(&clone, &["push", &remote, &branch]).await;
            success(&clone, &["commit", "--amend", "-m", "amended"]).await;
            success(&clone, &["push", &remote, &format!("+{branch}")]).await;
        }
    };
    let follower = async {
        let clone = fleet.local.path().join("follower");
        success(&path, &["clone", &remote, clone.to_str().unwrap()]).await;
        for _ in 0..4 * ROUNDS {
            // Git refuses a pack that leaves out what the client lacks.
            success(&clone, &["fetch", "origin"]).await;
        }
        success(&clone, &["fsck", "--strict"]).await;
    };
    let writers = futures_util::future::join_all((0..WRITERS).map(writer));
    futures_util::future::join(writers, follower).await;
    let mirror = fleet.local.path().join("mirror");
    let args = ["clone", "--mirror", &remote, mirror.to_str().unwrap()];
    success(&path, &args).await;
    success(&mirror, &["fsck", "--strict"]).await;
    assert_closures(&host, &repo, &mirror).await;
    let shown = success(&path, &["ls-remote", "--heads", &remote]).await;
    assert_eq!(shown.lines().count(), 1 + (WRITERS - 1) * ROUNDS);
    // The origin alone has the same refs and histories.
    repo.push_log.flushed().await;
    let origin = repo.push_log.capture().unwrap().unwrap();
    assert_eq!(
        &requests.refs(&repo).await,
        origin.ref_view().unwrap().refs()
    );
    host.stop(ShutdownMode::Preserve).await;
}

/// Git lists refs and asks for their values in two requests.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_gets_what_it_listed_just_before_a_push_replaced_it() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    allow_force_pushes(&host, &repo).await;
    // The log leaves branches with such long names to the direct path.
    let long = format!("refs/heads/{}", "n".repeat(115));
    let mut listed = Vec::new();
    for branch in ["amended", "deleted", "renamed"] {
        success(&path, &["switch", "--create", branch, "main"]).await;
        listed.push(commit(&path, branch).await);
        success(&path, &["push", &remote, branch]).await;
    }
    let rename = [format!("renamed:{long}"), ":renamed".to_owned()];
    push(&path, &remote, rename).await;

    success(&path, &["switch", "amended"]).await;
    success(&path, &["commit", "--amend", "-m", "again"]).await;
    success(&path, &["push", "--force", &remote, "amended"]).await;
    success(&path, &["push", &remote, ":deleted"]).await;
    push(&path, &remote, [format!(":{long}")]).await;
    for depth in ["--depth=1", "--depth=2147483647"] {
        let client = fleet.local.path().join(depth);
        success(&path, &["init", client.to_str().unwrap()]).await;
        let mut fetch = vec!["fetch", depth, &remote];
        fetch.extend(listed.iter().map(String::as_str));
        success(&client, &fetch).await;
        success(&client, &["fsck", "--strict"]).await;
    }
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_gets_what_it_listed_before_a_branch_grew_and_went_away() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    success(&path, &["switch", "--create", "topic"]).await;
    let listed = commit(&path, "listed").await;
    success(&path, &["push", &remote, "topic"]).await;
    commit(&path, "later").await;
    success(&path, &["push", &remote, "topic"]).await;
    success(&path, &["push", &remote, ":topic"]).await;
    let client = fleet.local.path().join("client");
    success(&path, &["init", client.to_str().unwrap()]).await;
    success(&client, &["fetch", &remote, &listed]).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_gets_what_it_listed_while_a_direct_push_waited() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&host).await;
    let remote = url(&host);
    success(&path, &["switch", "--create", "old"]).await;
    let old = commit(&path, "old").await;
    // The log leaves branches with such long names to the direct path.
    let update = |tip: &str, topic: &str| {
        let name = format!("refs/heads/{topic}-{}", "n".repeat(115));
        push(&path, &remote, [format!("{tip}:{name}")])
    };
    update("old", "old").await;
    success(&path, &["switch", "main"]).await;
    let next = commit(&path, "next").await;

    requests.take();
    requests.hold(LEAVES);
    let deletion = async {
        requests.arrival("PUT", LEAVES).await;
        let released = async {
            // By now the deletion waits for the other push to end.
            tokio::time::sleep(Duration::from_secs(1)).await;
            requests.release();
        };
        tokio::join!(update("", "old"), released);
    };
    tokio::join!(update("main", "next"), deletion);
    // A client can have listed both right before the deletion.
    let client = fleet.local.path().join("client");
    success(&path, &["init", client.to_str().unwrap()]).await;
    success(&client, &["fetch", &remote, &old, &next]).await;
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_reader_keeps_its_leaves_when_the_view_moves_to_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let server = host.server.as_ref().unwrap();
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    requests.arrival("PUT", LEAVES).await;
    // These share a run, so the origin never gets them under their own paths.
    for text in ["third", "fourth"] {
        commit(&path, text).await;
        pending.start(&repo, &path, &url(&host), &["main"]).await;
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    let opened = repo.open_capsule_repository(server, server.options, &cancel);
    let (_, repository) = opened.await.unwrap();
    let leaves = || {
        let capture = repo.push_log.capture().unwrap().unwrap();
        capture.layout().store().pending_objects().cloned().unwrap()
    };
    let before = leaves();
    pending.release(&requests).await;
    checkpoint(&repo).await;
    assert_ne!(leaves(), before);

    let blob = success(&path, &["rev-parse", "HEAD:third"]).await;
    let blob = gix_hash::ObjectId::from_hex(blob.as_bytes()).unwrap();
    let operation = repository.operation(OperationKind::Repository, &cancel);
    let operation = operation.await.unwrap();
    let object = operation.read_object(blob).await;
    let object = operation.finish(object).await.unwrap();
    assert_eq!(&object.data[..], b"third");
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &url(&host), clone.to_str().unwrap()]).await;
    success(&clone, &["fsck", "--strict"]).await;
    host.stop(ShutdownMode::Preserve).await;
}

/// The Cell holds back every answer, also to a read, until all of its earlier
/// commits are durable. Each further request would wait for the pushes before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_steady_push_asks_its_cells_only_what_it_cannot_know() {
    let fleet = Fleet::with_limits(Limits {
        recent: Duration::from_secs(60),
        lease: Duration::from_secs(60),
        ..Limits::default()
    });
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    let maintenance = pause_maintenance(&owner, &repo).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&ingress), "main"]).await;
    commit(&path, "third").await;
    let cells = [&owner, &ingress].map(|host| host.server.as_ref().unwrap().cells().unwrap());
    let before = cells.each_ref().map(|cells| cells.sent().len());
    success(&path, &["push", &url(&ingress), "main"]).await;
    let operations = |node: usize, target: fn(&Address) -> bool| {
        let sent = cells[node].sent().split_off(before[node]);
        let sent = sent.iter().filter(|sent| target(&sent.target));
        sent.map(|sent| sent.operation).collect::<Vec<_>>()
    };
    // The commit of one push also proves the owner to the client that lists the refs for
    // the next. That push needs no other proof than its own commit.
    let is_repository = |target: &Address| matches!(target, Address::Repository(_));
    assert_eq!(operations(0, is_repository), [APPEND]);
    assert_eq!(operations(1, is_repository), [0; 0]);
    // Each HTTP request checks that the name still belongs to the repository. It
    // reads the names themselves only after one of them changed.
    let is_name = |target: &Address| matches!(target, Address::Catalog(Partition::Names(_)));
    assert_eq!(operations(0, is_name), [NAMES; 2]);
    assert_eq!(operations(1, is_name), [NAMES; 2]);

    // Hold the next push until its grant expires. The owner should refresh
    // it locally and send just the append that can commit.
    let tip = commit(&path, "fourth").await;
    let remote = url(&ingress);
    let queued = async {
        tokio::join!(
            biased;
            repo.push_log.gather(1, git_log::Authority::settled()),
            async { success(&path, &["push", &remote, "main"]).await }
        );
    };
    tokio::time::timeout(Duration::from_secs(20), queued)
        .await
        .expect("queued push failed to refresh its grant");
    let appends = operations(0, is_repository);
    assert_eq!(appends.iter().filter(|&&op| op == APPEND).count(), 2);
    assert_eq!(remote_tip(&path, &ingress, "refs/heads/main").await, tip);
    drop(maintenance);
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

/// Send one Git request without the discovery that precedes it.
async fn post(remote: &str, service: &str, body: impl Into<reqwest::Body>) -> reqwest::Response {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    post_from(&http, remote, service, body).await
}

async fn post_from(
    http: &reqwest::Client,
    remote: &str,
    service: &str,
    body: impl Into<reqwest::Body>,
) -> reqwest::Response {
    let request = http
        .post(format!("{remote}/{service}"))
        .header("content-type", format!("application/x-{service}-request"))
        .header("git-protocol", "version=2")
        .body(body);
    request.send().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_the_last_owner_refuses_reaches_the_current_one() {
    let fleet = Fleet::with_options(HostOptions {
        open_cells: Some(8),
        limits: Limits {
            recent: Duration::from_secs(60),
            lease: Duration::ZERO,
            ..Limits::default()
        },
        ..HostOptions::default()
    });
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&owner).await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    assert_eq!(remote_tip(&path, &ingress, "refs/heads/main").await, first);

    fleet.crowd_out(&owner, repo.id).await;
    let before = owner.owner_requests.load(Ordering::Relaxed);
    let refs = post(&url(&ingress), "git-upload-pack", LIST.to_owned()).await;
    let (status, refs) = (refs.status(), refs.text().await.unwrap());
    assert!(refs.contains(&first), "{status}: {refs}");
    // The ingress sent the same body twice.
    let sent = owner.owner_requests.load(Ordering::Relaxed) - before;
    assert_eq!(sent, 2);

    fleet.crowd_out(&owner, repo.id).await;
    let second = commit(&path, "second").await;
    success(&path, &["push", &url(&ingress), "main"]).await;
    assert_eq!(remote_tip(&path, &ingress, "refs/heads/main").await, second);
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

/// The owner checks each request on arrival, however long ago it was found.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_goes_to_the_last_owner_without_another_lookup() {
    let fleet = Fleet::with_limits(Limits {
        recent: Duration::ZERO,
        lease: Duration::ZERO,
        ..Limits::default()
    });
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    fleet.empty_repository(&owner).await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    let list = async || {
        let refs = post(&url(&ingress), "git-upload-pack", LIST.to_owned()).await;
        assert_eq!(refs.status(), StatusCode::OK);
    };
    list().await;
    let before = owner.cells.client.sent().len();
    list().await;
    let sent = owner.cells.client.sent().split_off(before);
    let proofs = sent
        .iter()
        .filter(|sent| sent.operation == REPOSITORY_OWNER);
    assert_eq!(proofs.count(), 1, "{sent:?}");
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

/// Its owner has to check a request in any case.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_owner_checks_a_request_of_a_client_that_another_node_admitted() {
    let requests = Arc::new(Requests::default());
    let fleet = Fleet::with_accounts(&requests).await;
    let owner = fleet.start("owner", &requests).await;
    let token = fleet.token(&owner).await;
    let ingress_requests = requests.peer();
    let ingress = fleet.start("ingress", &ingress_requests).await;
    assert_eq!(token.list(&ingress).await, StatusCode::OK);
    // By then, nothing that a node read for the first request counts any longer.
    tokio::time::sleep(Duration::from_secs(3)).await;
    ingress_requests.take();
    let cells = &ingress.cells.client;
    let before = cells.sent().len();
    assert_eq!(token.list(&ingress).await, StatusCode::OK);
    assert_eq!(ingress_requests.take(), []);
    assert_eq!(cells.sent().len(), before);

    let accounts = fleet.accounts.unwrap();
    let revoke = accounts.write(Method::DELETE, &token.path, &token.cookie, json!({}));
    assert_eq!(revoke.await.status(), StatusCode::NO_CONTENT);
    assert_eq!(token.list(&ingress).await, StatusCode::UNAUTHORIZED);
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
    accounts.close().await;
}

/// Otherwise a client could find out which private repositories there are.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_without_access_ends_like_one_to_an_absent_repository() {
    let requests = Arc::new(Requests::default());
    let fleet = Fleet::with_accounts(&requests).await;
    let owner = fleet.start("owner", &requests).await;
    let token = fleet.token(&owner).await;
    owner.create_repository("secret").await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    // This node checked the token before.
    assert_eq!(token.list(&ingress).await, StatusCode::OK);
    // Push without the body. Its server asks for it once it wants to read it.
    let push = async |name: &str| {
        let host = ingress.origin.strip_prefix("http://").unwrap();
        let credential = STANDARD.encode(format!("crab:{}", token.secret));
        let head = format!(
            "POST /git/team/{name}.git/git-receive-pack HTTP/1.1\r\nhost: {host}\r\n\
             authorization: Basic {credential}\r\nexpect: 100-continue\r\n\
             content-length: 4\r\n\r\n"
        );
        let mut client = BufReader::new(TcpStream::connect(host).await.unwrap());
        client.write_all(head.as_bytes()).await.unwrap();
        let mut status = String::new();
        let reply = client.read_line(&mut status);
        let reply = tokio::time::timeout(Duration::from_secs(20), reply).await;
        reply.expect("the server waits for the body").unwrap();
        status
    };
    let absent = push("absent").await;
    // The first one finds the owner of the repository, so the second one could go there.
    assert_eq!(
        [push("secret").await, push("secret").await],
        [absent.clone(), absent]
    );
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
    fleet.accounts.unwrap().close().await;
}

/// The time would tell such a client which private repositories there are.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_without_access_never_waits_for_the_owner() {
    let requests = Arc::new(Requests::default());
    let mut fleet = Fleet::with_accounts(&requests).await;
    // Every request needs a proof of its own.
    fleet.options.limits.lease = Duration::ZERO;
    let host = fleet.start("owner", &requests).await;
    let token = fleet.token(&host).await;
    host.create_repository("secret").await;
    let host_url = host
        .origin
        .replacen("//", &format!("//crab:{}@", token.secret), 1);
    let list = async |name: &str| {
        let remote = format!("{host_url}/git/team/{name}.git");
        let refs = post(&remote, "git-upload-pack", LIST);
        let refs = tokio::time::timeout(Duration::from_secs(20), refs).await;
        refs.expect("a refusal waits for the owner").status()
    };
    let cells = &host.cells.client;
    cells.hold(Some(REPOSITORY_OWNER));
    // This is the token's first request. Later ones find its check in memory.
    let secret = list("secret").await;
    let absent = list("absent").await;
    cells.hold(None);
    assert_eq!(secret, absent);
    host.stop(ShutdownMode::Preserve).await;
    fleet.accounts.unwrap().close().await;
}

/// Each of these checks waits for storage or a Cell.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_reads_grants_and_the_owner_while_it_checks_a_token() {
    let requests = Arc::new(Requests::default());
    let fleet = Fleet::with_accounts(&requests).await;
    let host = fleet.start("owner", &requests).await;
    let token = fleet.token(&host).await;
    let cells = &host.cells.client;
    let before = cells.sent().len();
    requests.hold_reads(TOKENS);
    let grants = Address::Catalog(Partition::rows(token.repository));
    let asked = async {
        loop {
            let sent = cells.sent().split_off(before);
            if sent.iter().any(|sent| sent.target == grants)
                && sent.iter().any(|sent| sent.operation == REPOSITORY_OWNER)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let ahead = async {
        let ahead = tokio::time::timeout(Duration::from_secs(20), asked).await;
        requests.release();
        ahead.expect("the other checks waited for the token's");
    };
    let (listed, ()) = tokio::join!(token.list(&host), ahead);
    assert_eq!(listed, StatusCode::OK);
    host.stop(ShutdownMode::Preserve).await;
    fleet.accounts.unwrap().close().await;
}

/// Send a clone's requests one after another, and count the proofs that they need.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_needs_no_proof_of_its_own_during_a_lease() {
    for (lease, proofs) in [(Duration::ZERO, 2), (Duration::from_secs(60), 0)] {
        let fleet = Fleet::with_limits(Limits {
            lease,
            ..Limits::default()
        });
        let requests = Arc::new(Requests::default());
        let host = fleet.start("owner", &requests).await;
        let (_, path) = fleet.repository(&host).await;
        let cells = host.server.as_ref().unwrap().cells().unwrap();
        let before = cells.sent().len();
        let clone = fleet.local.path().join("clone");
        success(&path, &["clone", &url(&host), clone.to_str().unwrap()]).await;
        let sent = cells.sent().split_off(before);
        let asked = sent
            .iter()
            .filter(|sent| sent.operation == REPOSITORY_OWNER);
        assert_eq!(asked.count(), proofs, "lease of {lease:?}: {sent:?}");
        host.stop(ShutdownMode::Preserve).await;
    }
}

/// Each request needs a proof from after its arrival. The repository's Cell refuses
/// questions beyond the number that it takes at a time.
#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_of_fetches_finds_the_owner() {
    let fleet = Fleet::with_limits(Limits {
        lease: Duration::ZERO,
        ..Limits::default()
    });
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    fleet.empty_repository(&host).await;
    let (cells, remote) = (&host.cells.client, url(&host));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let list = async |_| {
        let refs = post_from(&http, &remote, "git-upload-pack", LIST).await;
        refs.status()
    };
    // Let the others arrive before the first one finds the owner.
    cells.hold(Some(REPOSITORY_OWNER));
    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cells.hold(None);
    };
    let crowd = futures_util::future::join_all((0..200).map(list));
    let (answers, ()) = tokio::join!(crowd, release);
    let refused = answers.iter().filter(|status| **status != StatusCode::OK);
    assert_eq!(refused.count(), 0);
    host.stop(ShutdownMode::Preserve).await;
}

#[cfg(feature = "git-assembly-qualification")]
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

#[cfg(feature = "git-assembly-qualification")]
fn assert_one_remote_build(owner: &Host, expected_producers: u64) {
    let report = owner
        .server
        .as_ref()
        .unwrap()
        .metrics
        .render(Default::default());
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
        ("offered", 1),
        ("accepted", 1),
        ("completed_remote", 1),
        ("refused", 0),
        ("rebuilt_local", 0),
    ] {
        let expected = format!(r#"crab_git_assembly_events_total{{event="{event}"}} {count}"#);
        assert!(report.lines().any(|line| line == expected), "{expected}");
    }
}

#[cfg(feature = "git-assembly-qualification")]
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
        assert_one_remote_build(&owner, 1);
    }
    let tip = commit(&path, "incremental").await;
    success(&path, &["push", &url(&owner), "main"]).await;
    let checkout = root.join("relayed");
    success(&checkout, &["fetch", "origin", "main"]).await;
    assert_eq!(success(&checkout, &["rev-parse", "FETCH_HEAD"]).await, tip);
    success(&checkout, &["fsck", "--strict"]).await;
    assert_one_remote_build(&owner, 2);
    peer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

#[cfg(feature = "git-assembly-qualification")]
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
    reads.take();
    reads.hold_reads(LEAVES);
    let fetch = async {
        let request = format!("0012command=fetch\n00010032want {tip}\n0009done\n0000");
        let response = post(&remote, "git-upload-pack", request).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.bytes().await.unwrap()
    };
    let revoke = async {
        reads.arrival("GET", LEAVES).await;
        let accounts = fleet.accounts.as_ref().unwrap();
        let revoked = accounts
            .write(Method::DELETE, &token.path, &token.cookie, json!({}))
            .await;
        reads.release();
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    };
    let (body, ()) = tokio::time::timeout(Duration::from_secs(45), async {
        tokio::join!(fetch, revoke)
    })
    .await
    .unwrap();
    assert_one_remote_build(&owner, 1);
    // The non-multiplexed packfile header and empty keepalives are legal.
    // A data channel carrying even a prefix of the pack is not.
    assert!(crate::tests::git::sideband_channel(&body, 1).is_empty());
    assert!(!crate::tests::git::sideband_channel(&body, 3).is_empty());
    peer.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
    fleet.accounts.unwrap().close().await;
}

/// The owner checks every clone, but sends the same reply to another node only once.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_repeats_a_reply_that_the_owner_only_confirms() {
    let fleet = Fleet::with_limits(Limits {
        recent: Duration::from_secs(60),
        ..Limits::default()
    });
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let (_, path) = fleet.repository(&owner).await;
    let ingress = fleet.start("ingress", &requests.peer()).await;
    let tip = remote_tip(&path, &ingress, "refs/heads/main").await;
    let clone = async |host: &Host| {
        let request = format!("0012command=fetch\n00010032want {tip}\n0009done\n0000");
        let reply = post(&url(host), "git-upload-pack", request).await;
        reply.bytes().await.unwrap()
    };
    let reply = clone(&owner).await;
    assert!(reply.ends_with(b"0000"));
    assert_eq!(clone(&ingress).await, reply);
    for (host, copy) in [(&owner, "of the owner"), (&ingress, "of the ingress")] {
        let replies = &host.server.as_ref().unwrap().replies;
        replies.replace_kept(copy.as_bytes());
        assert_eq!(clone(host).await, copy);
    }
    ingress.stop(ShutdownMode::Preserve).await;
    owner.stop(ShutdownMode::Preserve).await;
}

/// The last owner lists and fetches refs for a moment after its last proof. It would
/// not show a push that the next one already accepted.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_owner_accepts_no_push_while_the_last_one_may_read() {
    let earlier_lease = Duration::from_secs(5);
    let fleet = Fleet::with_limits(Limits {
        earlier_lease,
        ..Limits::default()
    });
    let requests = Arc::new(Requests::default());
    let last = fleet.start("last", &requests).await;
    let (_, path) = fleet.repository(&last).await;
    let next = fleet.start("next", &requests.peer()).await;
    let tip = commit(&path, "second").await;
    let handed_over = Instant::now();
    last.stop(ShutdownMode::Handoff).await;
    success(&path, &["push", &url(&next), "main"]).await;
    let waited = handed_over.elapsed();
    assert!(waited >= earlier_lease, "accepted after {waited:?}");
    assert_eq!(remote_tip(&path, &next, "refs/heads/main").await, tip);
    next.stop(ShutdownMode::Preserve).await;
}

/// Every owner takes the next epoch, so no other node had the repository in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_waits_for_no_lease_after_it_loads_a_repository_again() {
    let fleet = Fleet::with_options(HostOptions {
        open_cells: Some(8),
        ..HostOptions::default()
    });
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let first = repo.push_log.leased_until();
    assert!(first.is_some());
    fleet.crowd_out(&host, repo.id).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    assert_eq!(repo.push_log.leased_until(), first);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_lost_a_repository_refuses_no_push_to_it() {
    let fleet = Fleet::with_options(HostOptions {
        open_cells: Some(8),
        limits: Limits {
            recent: Duration::from_secs(60),
            ..Limits::default()
        },
        ..HostOptions::default()
    });
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let tip = commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    // This branch does not exist, so its owner refuses to delete it.
    let command = format!("{tip} {} refs/heads/topic\0report-status", "0".repeat(40));
    let command = format!("{:04x}{command}0000", command.len() + 4);
    let delete = async || {
        let reply = post(&url(&host), "git-receive-pack", command.clone()).await;
        (reply.status().as_u16(), reply.text().await.unwrap())
    };
    let refused = delete().await;
    assert!(refused.1.contains("ng refs/heads/topic"), "{refused:?}");

    fleet.crowd_out(&host, repo.id).await;
    // Another owner could have the branch by now.
    let lost = delete().await;
    assert_eq!(lost.0, 503, "{lost:?}");
    assert_eq!(delete().await, refused);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_push_with_a_delivery_wakes_the_webhook_sender() {
    let fleet = Fleet::with_options(HostOptions {
        webhooks: true,
        ..HostOptions::default()
    });
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let sender = host.server.as_ref().unwrap().webhook_sender.as_ref();
    let sender = sender.unwrap();
    let wakes = async |message: &str| {
        sender.take_dirty();
        commit(&path, message).await;
        success(&path, &["push", &url(&host), "main"]).await;
        sender.take_dirty().contains(&repo.id)
    };
    assert!(!wakes("second").await);

    let hook = json!({
        "kind": "create", "id": Uuid::now_v7(), "url": "http://127.0.0.1:9/hook",
        "push": true, "pull_request": false,
    });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = http
        .post(format!(
            "{}/api/repos/team/repo/settings/webhooks",
            host.origin
        ))
        .header("x-crab-repository-id", repo.id.to_string())
        .json(&hook);
    request.send().await.unwrap().error_for_status().unwrap();
    assert!(wakes("third").await);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pushes_that_arrive_together_share_one_append() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let remote = url(&host);
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let server = host.server.as_ref().unwrap();
    // A push returns its slot before it waits for the log.
    let count = 3 * server.receive_admission.local_capacity();
    let mut tips = BTreeMap::new();
    for number in 0..count {
        let branch = format!("topic-{number}");
        success(&path, &["switch", "--create", &branch, "main"]).await;
        let tip = commit(&path, &branch).await;
        tips.insert(format!("refs/heads/{branch}"), tip);
    }

    let cells = server.cells().unwrap();
    let before = cells.sent().len();
    let pushes = tips.keys().map(async |name| {
        success(&path, &["push", &remote, name]).await;
    });
    let ready = std::future::ready(());
    tokio::join!(repo.push_log.gather(count, ready), join_all(pushes));
    let sent = cells.sent().split_off(before);
    let appends = sent
        .iter()
        .filter(|sent| sent.target == Address::Repository(repo.id) && sent.operation == APPEND);
    assert_eq!(appends.count(), 1);

    assert_closures(&host, &repo, &path).await;
    for (name, tip) in &tips {
        assert_eq!(remote_tip(&path, &host, name).await, *tip);
        wait_for_origin(&requests, &repo, name, tip).await;
    }
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn frequent_fetches_find_refs_without_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    close_log(&host, &repo, &path).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !repo.push_log.is_open() {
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
async fn asking_for_the_refs_to_push_to_opens_the_log() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    close_log(&host, &repo, &path).await;
    let remote = url(&host);
    success(&path, &["push", "--dry-run", &remote, "HEAD:topic"]).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !repo.push_log.is_open() {
        assert!(Instant::now() < deadline, "the log stayed closed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    host.stop(ShutdownMode::Preserve).await;
}

/// Each listing would otherwise repeat an opening that fails, one after another.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_opening_is_not_repeated_by_the_next_listing() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    close_log(&host, &repo, &path).await;
    let remote = url(&host);
    requests.take();
    requests.refuse(PINS);
    let push = ["push", "--dry-run", &remote, "HEAD:topic"];
    success(&path, &push).await;
    requests.arrival("PUT", PINS).await;
    success(&path, &push).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut later = requests.take().into_iter();
    assert!(!later.any(|(verb, key)| verb == "PUT" && key.contains(PINS)));
    requests.release();
    host.stop(ShutdownMode::Preserve).await;
}

/// Only a first branch that becomes the default one also changes the root.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_push_to_the_default_branch_leaves_its_ref_to_the_worker() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.empty_repository(&host).await;
    let remote = url(&host);
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    pending.start(&repo, &path, &remote, &["main"]).await;
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, tip);
    pending.release(&requests).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &tip).await;
    host.stop(ShutdownMode::Preserve).await;
}

/// A protected branch can only be created while the repository has no branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_beside_the_first_one_creates_no_protected_branch() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.empty_repository(&host).await;
    protect(&host, &repo, 0, &["main", "release"]).await;
    let remote = url(&host);
    let held = repo.push_log.hold("refs/heads/main").await;
    let first = ["push", &remote, "main"];
    let second = async {
        // The first push passed the rules and is about to commit.
        while Arc::strong_count(tokio::sync::OwnedRwLockWriteGuard::rwlock(&held)) < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let push = ["push", &remote, "main", "main:release"];
        let release = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            drop(held);
        };
        tokio::join!(git(&path, &push), release).0
    };
    let (_, second) = tokio::join!(success(&path, &first), second);
    assert!(!second.status.success());
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    assert_eq!(remote_tip(&path, &host, "refs/heads/main").await, tip);
    assert_eq!(remote_tip(&path, &host, "refs/heads/release").await, "");
    host.stop(ShutdownMode::Preserve).await;
}

/// A client lists the refs and asks for their values in two requests.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_from_a_quiet_repository_reads_its_refs_once() {
    // Other repositories can have taken all the memory for that.
    for (is_full, reads) in [(false, 1), (true, 2)] {
        let fleet = Fleet::new();
        let requests = Arc::new(Requests::default());
        let host = fleet.start("owner", &requests).await;
        let (repo, path) = fleet.repository(&host).await;
        let maintenance = pause_maintenance(&host, &repo).await;
        let clone = fleet.local.path().join("clone");
        let source = path.to_str().unwrap();
        success(&path, &["clone", source, clone.to_str().unwrap()]).await;
        let second = commit(&path, "second").await;
        push(&path, &url(&host), ["main".to_owned()]).await;
        close_log(&host, &repo, &path).await;
        let room = &host.server.as_ref().unwrap().listed_refs;
        let others = if is_full {
            crate::repository::LISTED_REFS
        } else {
            0
        };
        repo.forget_listed();
        let others = room.try_acquire_many(others as u32).unwrap();
        requests.take();
        success(&clone, &["fetch", &url(&host), "main"]).await;
        assert_eq!(success(&clone, &["rev-parse", "FETCH_HEAD"]).await, second);
        let requests = requests.take();
        let roots = requests.iter().filter(|(_, key)| key.ends_with("/v2/root"));
        assert_eq!(roots.count(), reads, "{requests:?}");
        drop((maintenance, others));
        host.stop(ShutdownMode::Preserve).await;
    }
}

/// What a request does with the repository's root, refs, checkpoint and runs.
fn shown(requests: Vec<(&'static str, String)>) -> Vec<String> {
    const KINDS: [&str; 5] = [
        "root",
        "refs/heads",
        "checkpoints",
        "capsules",
        "transactions",
    ];
    let shown = requests.into_iter().filter_map(|(verb, key)| {
        let (_, key) = key.split_once("/v2/")?;
        let kind = KINDS.iter().find(|kind| key.starts_with(**kind))?;
        Some(format!("{verb} {kind}"))
    });
    shown.collect()
}

/// Clients often return to a repository whose refs stayed the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_after_another_one_reads_only_whether_refs_changed() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    let remote = url(&host);
    let second = commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    close_log(&host, &repo, &path).await;
    let mut seen = Vec::new();
    for name in ["first", "next"] {
        repo.forget_listed();
        requests.take();
        let clone = fleet.local.path().join(name);
        success(&path, &["init", clone.to_str().unwrap()]).await;
        success(&clone, &["fetch", &remote, "main"]).await;
        let tip = success(&clone, &["rev-parse", "FETCH_HEAD"]).await;
        seen.push((tip, shown(requests.take())));
    }
    let next = ["GET root", "LIST refs/heads"].map(str::to_owned).to_vec();
    let (_, mut last) = seen.pop().unwrap();
    // These two are sent at the same time.
    last.sort_unstable();
    assert_eq!(last, next, "after {seen:?}");
    assert_eq!(seen[0].0, second);
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// The push that ends a pause pays for all of these requests one after another.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_continues_what_the_last_one_left_at_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    let remote = url(&host);
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    repo.push_log.end_session().await;
    let server = host.server.as_ref().unwrap();
    // The worker learns what it left there after its session ended.
    let deadline = Instant::now() + Duration::from_secs(20);
    let tip = success(&path, &["rev-parse", "HEAD"]).await;
    let is_renewed = || {
        let last = server.last_views.of(&repo.identity);
        last.is_some_and(|last| last.view.refs().get("refs/heads/main") == Some(&tip))
    };
    while !is_renewed() {
        assert!(Instant::now() < deadline, "the view stayed behind");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let owner = host.cells.client.repository_owner(repo.id).await.unwrap();
    requests.take();
    repo.push_log.expect_push(server, &repo, owner.epoch);
    while !repo.push_log.is_open() {
        assert!(Instant::now() < deadline, "the log stayed closed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let requests = requests.take();
    let is_pin = |(verb, key): &(&str, String)| *verb == "PUT" && key.contains(PINS);
    let last_pin = requests.iter().rposition(is_pin).unwrap();
    let is_ref = |(_, key): &(&str, String)| key.starts_with(REFS);
    let first_ref = requests.iter().position(is_ref).unwrap();
    // Garbage collection could otherwise remove what the session builds on.
    assert!(last_pin < first_ref, "{requests:?}");
    let mut shown = shown(requests);
    shown.sort_unstable();
    assert_eq!(shown, ["GET root", "LIST refs/heads"]);
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// The owner's open view holds the leaves and closures that such a fetch needs.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_of_new_commits_needs_nothing_from_the_origin() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    let remote = url(&host);
    commit(&path, "second").await;
    success(&path, &["push", &remote, "main"]).await;
    let clone = fleet.local.path().join("clone");
    success(&path, &["clone", &remote, clone.to_str().unwrap()]).await;
    let third = commit(&path, "third").await;
    success(&path, &["push", &remote, "main"]).await;
    // Someone starts a branch from an older commit.
    success(&path, &["switch", "--create", "topic", "HEAD~1"]).await;
    let topic = commit(&path, "topic").await;
    success(&path, &["push", &remote, "topic"]).await;
    // The client's own commit is unknown to the server.
    commit(&clone, "local").await;

    requests.hold(REPOSITORY);
    requests.hold_reads(REPOSITORY);
    let fetched = success(&clone, &["fetch", "origin"]);
    let fetched = tokio::time::timeout(Duration::from_secs(20), fetched).await;
    fetched.expect("a fetch waited for the origin");
    for (branch, tip) in [("origin/main", third), ("origin/topic", topic)] {
        assert_eq!(success(&clone, &["rev-parse", branch]).await, tip);
    }
    success(&clone, &["fsck", "--strict"]).await;
    requests.release();
    drop(maintenance);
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
    repo.push_log.flushed().await;
    requests.take();
    // Another process has no copy of the leaves that the owner uploaded.
    let store = Store::new(requests.clone()).with_target_identity([7; 32]);
    let layout = StoreLayout::with_global_prefix(
        store,
        repo.layout.repo_prefix().to_owned(),
        repo.layout.global_prefix().to_owned(),
    );
    assert!(builds_indexes(&host, &repo, layout).await);
    let mut leaves = requests.take();
    leaves.retain(|(verb, path)| *verb != "PUT" && path.contains(LEAVES));
    leaves.sort_unstable();
    let reads = leaves.len();
    leaves.dedup();
    assert_eq!((reads, leaves.len()), (3, 3), "{leaves:#?}");
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// The next write of the log would make the indexes useless.
#[tokio::test(flavor = "multi_thread")]
async fn background_maintenance_builds_indexes_once_the_origin_has_every_push() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    repo.push_log.flushed().await;
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    commit(&path, "second").await;
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    let before = builds_indexes(&host, &repo, repo.layout.clone()).await;
    pending.release(&requests).await;
    repo.push_log.flushed().await;
    let after = builds_indexes(&host, &repo, repo.layout.clone()).await;
    assert_eq!([before, after], [false, true]);
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_find_the_owner_while_a_commit_waits_for_durability() {
    let fleet = Fleet::with_limits(Limits {
        lease: Duration::ZERO,
        ..Limits::default()
    });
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
    let client = &owner.cells.client;
    let archive = |expected_version, archived| {
        let (client, id) = (client.clone(), repo.id);
        tokio::spawn(async move {
            let change = ReplaceRepositoryLifecycleInput {
                expected_version,
                archived,
            };
            let identity = crate::app::mutation_identity().unwrap();
            let command = client.command::<ReplaceRepositoryLifecycle>(id, identity, change);
            command.await.unwrap();
        })
    };
    let repository = || client.query::<GetRepositoryLifecycle>(repo.id, None, ());
    let membership =
        || client.query::<ReadView>(Address::Catalog(Partition::rows(repo.id)), None, ());
    let blink = Duration::from_millis(200);
    let mut version = 0;
    loop {
        bucket.execute_batch("BEGIN IMMEDIATE").unwrap();
        let commit = archive(version, true);
        let started = Instant::now();
        while tokio::time::timeout(blink, repository()).await.is_ok() {
            let waited = started.elapsed();
            assert!(waited < Duration::from_secs(5), "no commit is pending");
        }
        // Both answers must arrive well before the held lease renewals expire.
        let answer = async |host: &Host| {
            let reply = tokio::time::timeout(Duration::from_secs(3), refs(host)).await;
            reply.is_ok_and(|refs| refs.contains(&tip))
        };
        let answers = tokio::join!(answer(&owner), answer(&ingress));
        let quiet = tokio::time::timeout(blink, membership()).await.is_ok();
        assert!(!commit.is_finished());
        bucket.execute_batch("ROLLBACK").unwrap();
        commit.await.unwrap();
        // The catalog cleans up a second after a write, and reads of the
        // membership wait for that commit too. Such a round proves nothing.
        if quiet {
            assert_eq!(answers, (true, true), "the owner or the ingress waited");
            break;
        }
        membership().await.unwrap();
        archive(version + 1, false).await.unwrap();
        version += 2;
    }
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
    let owner_repo = repo;
    let repo = server.repositories.by_id(owner_repo.id).unwrap();
    let tip = async || repo.ref_oid("refs/heads/main").await.unwrap().unwrap();
    let first = success(&path, &["rev-parse", "HEAD"]).await;
    requests.hold(HEADS);
    let mut pending = PendingPushes::default();
    let second = commit(&path, "second").await;
    pending
        .start(&owner_repo, &path, &url(&owner), &["main"])
        .await;
    assert_eq!(tip().await, first);

    let mut caught_up = Box::pin(server.catch_up(&repo));
    let early = tokio::time::timeout(Duration::from_secs(1), &mut caught_up).await;
    assert!(early.is_err(), "the owner has not installed the push");
    pending.release(&requests).await;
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
    assert!(repo.push_log.is_open());
    repo.push_log.leave(proof.epoch + 1).await.unwrap();
    assert!(!repo.push_log.is_open());
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_requests_on_any_node_reach_the_owner() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let owner = fleet.start("owner", &requests).await;
    let cells = owner.server.as_ref().unwrap().cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let (repo, path) = fleet.repository(&owner).await;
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
    let mut pending = PendingPushes::default();
    pending
        .start(&repo, &path, &url(&owner), &["feature"])
        .await;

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
    pending.release(&requests).await;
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
    let domain = cellule::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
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
async fn reads_alone_keep_no_pushes_in_memory() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    commit(&path, "second").await;
    success(&path, &["push", &url(&host), "main"]).await;
    let leaves = || {
        let capture = repo.push_log.capture().unwrap()?;
        capture.layout().store().pending_objects().cloned()
    };
    let pushed = leaves().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while leaves().is_none_or(|leaves| leaves == pushed) {
        assert!(Instant::now() < deadline);
        success(&path, &["ls-remote", &url(&host)]).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    host.stop(ShutdownMode::Preserve).await;
}

/// Opening a session takes several requests to storage one after another.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_after_a_pause_opens_no_other_session() {
    let fleet = Fleet::new();
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, path) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    wait_for_quiet_log(&host, &repo).await;
    let second = commit(&path, "second").await;
    // The worker writes the ref only after its held leaf.
    requests.hold(LEAVES);
    let mut pending = PendingPushes::default();
    requests.take();
    pending.start(&repo, &path, &url(&host), &["main"]).await;
    let mut asked = requests.take();
    asked.retain(|(verb, key)| key.starts_with(REFS) || (*verb == "PUT" && key.contains(PINS)));
    assert!(asked.is_empty(), "{asked:?}");
    pending.release(&requests).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &second).await;
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
}

/// The other nodes ask the owner of each pin whether it still runs. That would load the
/// Cell again and again.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_session_ends_once_its_cell_is_unloaded() {
    let fleet = Fleet::with_options(HostOptions {
        open_cells: Some(8),
        ..HostOptions::default()
    });
    let requests = Arc::new(Requests::default());
    let host = fleet.start("owner", &requests).await;
    let (repo, _) = fleet.repository(&host).await;
    let maintenance = pause_maintenance(&host, &repo).await;
    wait_for_quiet_log(&host, &repo).await;
    requests.take();
    fleet.crowd_out(&host, repo.id).await;
    let released = requests.arrival("DELETE", PINS);
    let released = tokio::time::timeout(Duration::from_secs(20), released).await;
    released.expect("the pin outlasted its Cell");
    assert!(!repo.push_log.is_open());
    drop(maintenance);
    host.stop(ShutdownMode::Preserve).await;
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
    // The log starts again once the sweep has ended.
    let third = commit(&path, "third").await;
    success(&path, &["push", &url(&host), "main"]).await;
    wait_for_origin(&requests, &repo, "refs/heads/main", &third).await;
    host.stop(ShutdownMode::Preserve).await;
}
