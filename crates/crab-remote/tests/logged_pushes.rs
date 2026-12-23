//! Push real Git history the way a log owner does: prepare, accept, then install.
#![cfg(feature = "publication")]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crab_git::{
    incoming_pack::{ReceiveLimits, ScratchSpace},
    receive_plan::{GraphLimits, RefPolicy, RefUpdate},
};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, CapsuleRepositoryCapture, CapsuleRepositoryView,
};
use crab_remote::checkpoint::maintain_capsule_repository;
use crab_remote_git::{
    ObjectLimits, OperationLimits, RemoteGitRuntime, RepositoryIdentity, RepositoryOptions,
};
use crab_storage::{
    StorageObservation, StorageObserver, StorageOperation, Store, StoreLayout, VerifiedReadCache,
};
use crab_write::capsule_protocol::{InstalledHeads, install_logged};
use gix_hash::ObjectId;
use tokio_util::sync::CancellationToken;

const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const LIMITS: CapsuleReadLimits = CapsuleReadLimits {
    max_capsule_bytes: LIMIT,
    max_frontier_bytes: LIMIT,
};
const PACK: ReceiveLimits = ReceiveLimits {
    max_pack_bytes: LIMIT,
    max_objects: 10_000_000,
    max_object_bytes: 64 * 1024 * 1024,
    max_inflated_bytes: LIMIT,
    max_delta_depth: 128,
};
const GRAPH: GraphLimits = GraphLimits {
    max_ref_updates: 16,
    max_graph_steps: 100_000_000,
    max_object_bytes: 64 * 1024 * 1024,
    max_read_bytes: LIMIT,
};

const MAIN: &str = "refs/heads/main";
const PERSON: &str = "Test <test@example.invalid> 1700000000 +0000";

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

fn git(directory: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

/// One base commit with `files` files, then `pushes` commits spread over `branches`.
fn history(
    directory: &Path,
    files: usize,
    branches: usize,
    pushes: usize,
) -> (ObjectId, Vec<ObjectId>) {
    git(directory, &["init", "--bare", "--quiet", "."], b"");
    let mut stream = Vec::new();
    writeln!(
        stream,
        "commit refs/heads/base\nmark :1\ncommitter {PERSON}"
    )
    .unwrap();
    writeln!(stream, "data 4\nbase").unwrap();
    for file in 0..files {
        let content = blake3::hash(&file.to_le_bytes()).to_hex().repeat(4);
        writeln!(stream, "M 100644 inline d{:03}/f{file:06}", file / 100).unwrap();
        writeln!(stream, "data {}\n{content}", content.len()).unwrap();
    }
    for push in 0..pushes {
        let branch = push % branches;
        writeln!(stream, "commit refs/heads/b{branch}\nmark :{}", push + 2).unwrap();
        writeln!(stream, "committer {PERSON}\ndata 4\npush").unwrap();
        if push < branches {
            writeln!(stream, "from :1").unwrap();
        }
        let content = blake3::hash(&(files + push).to_le_bytes())
            .to_hex()
            .repeat(16);
        writeln!(stream, "M 100644 inline perf/{branch}/{push:06}").unwrap();
        writeln!(stream, "data {}\n{content}", content.len()).unwrap();
    }
    git(
        directory,
        &["fast-import", "--quiet", "--export-marks=marks"],
        &stream,
    );
    let marks = std::fs::read_to_string(directory.join("marks")).unwrap();
    let mut commits = marks
        .lines()
        .map(|line| {
            let (mark, oid) = line.split_once(' ').unwrap();
            let mark = mark[1..].parse::<usize>().unwrap();
            (mark, ObjectId::from_hex(oid.as_bytes()).unwrap())
        })
        .collect::<Vec<_>>();
    commits.sort_unstable();
    let mut commits = commits.into_iter().map(|(_, oid)| oid);
    (commits.next().unwrap(), commits.collect())
}

#[derive(Default)]
struct Times(BTreeMap<&'static str, Vec<Duration>>);

impl Times {
    fn add(&mut self, name: &'static str, started: Instant) {
        self.0.entry(name).or_default().push(started.elapsed());
    }

    async fn of<T>(&mut self, name: &'static str, work: impl Future<Output = T>) -> T {
        let started = Instant::now();
        let output = work.await;
        self.add(name, started);
        output
    }

    fn report(&mut self, last: usize) {
        let mut total = 0.0;
        for (name, times) in &mut self.0 {
            let first = times.len().saturating_sub(last);
            let times = &mut times[first..];
            times.sort_unstable();
            let millis = |time: Duration| time.as_secs_f64() * 1000.0;
            let mean = times.iter().copied().map(millis).sum::<f64>() / times.len() as f64;
            total += mean;
            println!(
                "{name:<24} mean {mean:7.2} ms  p50 {:7.2}  p95 {:7.2}",
                millis(times[times.len() / 2]),
                millis(times[times.len() * 95 / 100]),
            );
        }
        println!("{:<24} mean {total:7.2} ms", "total");
    }
}

/// The owner of one repository's push log.
struct Session {
    layout: StoreLayout<Store>,
    runtime: Arc<RemoteGitRuntime>,
    capture: CapsuleRepositoryCapture,
    /// The last opened view. Each push continues it, as the server does.
    view: Option<CapsuleRepositoryView>,
    installed: InstalledHeads,
    times: Times,
}

impl Session {
    async fn new(store: Store) -> Self {
        let layout = StoreLayout::new(store, "repositories/logged-pushes".to_owned());
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), MAIN)
            .await
            .unwrap();
        Self {
            capture: capture(&layout).await,
            runtime: Arc::new(RemoteGitRuntime::default()),
            layout,
            view: None,
            installed: InstalledHeads::default(),
            times: Times::default(),
        }
    }

    async fn open(&self) -> CapsuleRepositoryView {
        match &self.view {
            Some(last) => self.capture.git_view_after(last, LIMITS).await,
            None => self.capture.git_view(LIMITS).await,
        }
        .unwrap()
    }

    /// Fold every push into a checkpoint and capture the new root.
    async fn checkpoint(&mut self) {
        let cancel = CancellationToken::new();
        maintain_capsule_repository(&self.layout, 1, LIMIT, LIMIT, &cancel)
            .await
            .unwrap();
        self.capture = capture(&self.layout).await;
    }

    async fn push(&mut self, directory: &Path, updates: Vec<RefUpdate>) {
        let cancel = CancellationToken::new();
        let mut revisions = String::new();
        for new in updates.iter().filter_map(|update| update.new) {
            revisions.push_str(&format!("{new}\n"));
        }
        let scratch = tempfile::tempdir().unwrap();
        let incoming = (!revisions.is_empty()).then(|| {
            for tip in self.capture.ref_view().unwrap().refs().values() {
                revisions.push_str(&format!("^{tip}\n"));
            }
            let args = ["pack-objects", "--stdout", "--revs", "--thin", "--quiet"];
            let pack = git(directory, &args, revisions.as_bytes());
            let incoming = scratch.path().join("incoming.pack");
            std::fs::write(&incoming, pack).unwrap();
            std::io::BufReader::new(std::fs::File::open(incoming).unwrap())
        });

        let started = Instant::now();
        let view = self.open().await;
        self.times.add("1 view", started);
        let options = RepositoryOptions::new(
            ObjectLimits::default(),
            OperationLimits {
                max_logical_objects: 100_000_000,
                max_storage_requests: 1_000_000,
                ..OperationLimits::default()
            },
        )
        .unwrap();
        let repository = view.git_repository_from_store(
            self.layout.clone(),
            RepositoryIdentity::new("memory", "push-cost", 1).unwrap(),
            Arc::clone(&self.runtime),
            options,
            LIMIT,
            &cancel,
            None,
        );
        let repository = self.times.of("2 repository", repository).await.unwrap();
        let proof = view.git_visibility();
        let proof = self.times.of("3 proof", proof).await.unwrap();
        let prepared = crab_remote::prepare::prepare_capsule(
            repository,
            proof,
            ScratchSpace::new(scratch.path(), PACK),
            incoming,
            updates.clone(),
            BTreeMap::new(),
            &cancel,
            crab_remote::prepare::Options {
                inspect_visible_tip: None,
                subtree: None,
                layout: self.layout.clone(),
                graph: GRAPH,
                pack: PACK,
                policy: |_: &str| RefPolicy {
                    allow_delete: true,
                    allow_non_fast_forward: true,
                    inspect_linear_history: false,
                },
            },
        );
        let prepared = self.times.of("4 prepare", prepared).await.unwrap();
        let limits = crab_read::dependency_proof::DependencyProofLimits {
            max_dependencies: 16,
            max_total_file_bytes: LIMIT,
            max_duration: Duration::from_secs(60),
            lookup: crab_metadata::file_index_lookup::FileIndexLookupLimits {
                max_files: 16,
                max_shard_visits: 16,
                max_shard_bytes: LIMIT,
                max_recipe_entries: 1024,
            },
            content: crab_read::pointer_proof::PointerProofLimits {
                max_file_bytes: LIMIT,
                max_shard_bytes: LIMIT,
                max_xorb_bytes: LIMIT,
                max_read_bytes: LIMIT,
                max_chunks: 1024,
                max_duration: Duration::from_secs(60),
            },
        };
        let artifacts = prepared.upload_capsule(&view, limits, &cancel);
        let artifacts = self.times.of("5 upload", artifacts).await.unwrap();
        let mut heads = BTreeMap::new();
        for update in &updates {
            if let Some(head) = self.capture.committed_ref_head(&update.name).unwrap() {
                heads.insert(update.name.clone(), head);
            }
        }
        let mut accepted = None;
        let plan = "a".repeat(64);
        let commit = artifacts.commit_logged(&plan, &heads, &cancel, |_, logged| {
            accepted = Some(logged);
            std::future::ready(Ok(()))
        });
        let committed = self.times.of("6 commit", commit).await.unwrap();
        assert!(matches!(
            committed,
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        let accepted = accepted.unwrap();
        let leaf = self.layout.capsule_path(&accepted.publication.run_hash);
        self.layout
            .store()
            .put_if_absent(&leaf, accepted.leaf)
            .await
            .unwrap();
        let capture = self.capture.with_accepted(&accepted.heads);
        self.capture = self.times.of("7 accept", capture).await.unwrap();
        let started = Instant::now();
        self.view = Some(view);
        self.times.add("8 keep view", started);
        // The log's owner installs heads later, outside any push.
        install_logged(
            &self.layout,
            self.capture.root_snapshot().record().root(),
            &[&accepted.heads],
            &mut self.installed,
        )
        .await
        .unwrap();
    }
}

async fn capture(layout: &StoreLayout<Store>) -> CapsuleRepositoryCapture {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    CapsuleRepositoryCapture::capture(layout.clone(), root, None)
        .await
        .unwrap()
}

/// Repeatable choices for random histories.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((value ^ (value >> 31)) % limit as u64) as usize
    }

    fn pick<T: Clone>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())].clone()
    }
}

/// A developer's clone with every commit that was ever pushed.
struct Developer {
    directory: tempfile::TempDir,
    random: Random,
    commits: Vec<ObjectId>,
    parents: BTreeMap<ObjectId, Vec<ObjectId>>,
}

impl Developer {
    fn new(seed: u64) -> Self {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "--bare", "--quiet", "."], b"");
        Self {
            directory,
            random: Random(seed),
            commits: Vec::new(),
            parents: BTreeMap::new(),
        }
    }

    /// Commit a few changes. Contents repeat, so reverts and renames occur.
    fn commit(&mut self, parents: Vec<ObjectId>) -> ObjectId {
        let number = self.commits.len();
        let message = format!("commit {number}");
        let mut stream = format!("commit refs/scratch/{number}\nmark :1\ncommitter {PERSON}\n");
        stream.push_str(&format!("data {}\n{message}\n", message.len()));
        for (position, parent) in parents.iter().enumerate() {
            let relation = if position == 0 { "from" } else { "merge" };
            stream.push_str(&format!("{relation} {parent}\n"));
        }
        for _ in 0..=self.random.below(3) {
            let file = format!("d{}/f{}", self.random.below(4), self.random.below(8));
            if self.random.below(5) == 0 {
                stream.push_str(&format!("D {file}\n"));
                continue;
            }
            let content = format!("content {}", self.random.below(60));
            stream.push_str(&format!(
                "M 100644 inline {file}\ndata {}\n{content}\n",
                content.len()
            ));
        }
        let args = ["fast-import", "--quiet", "--export-marks=marks"];
        git(self.directory.path(), &args, stream.as_bytes());
        let marks = std::fs::read(self.directory.path().join("marks")).unwrap();
        let commit = ObjectId::from_hex(&marks[3..43]).unwrap();
        self.commits.push(commit);
        self.parents.insert(commit, parents);
        commit
    }

    fn tag(&mut self, name: &str) -> ObjectId {
        let target = self.random.pick(&self.commits);
        let number = self.random.below(1000);
        let tag =
            format!("object {target}\ntype commit\ntag {name}\ntagger {PERSON}\n\n{number}\n");
        let tag = git(self.directory.path(), &["mktag"], tag.as_bytes());
        ObjectId::from_hex(tag.trim_ascii_end()).unwrap()
    }

    /// Choose where a push moves `name`. `None` deletes it.
    fn moved(&mut self, name: &str, old: Option<ObjectId>) -> Option<ObjectId> {
        let any = self.random.pick(&self.commits);
        if name.starts_with("refs/tags/") {
            return match (old, self.random.below(4)) {
                (Some(_), 0) => None,
                (_, 1) => Some(any),
                _ => Some(self.tag(name)),
            };
        }
        let Some(old) = old else {
            return Some(match self.random.below(3) {
                0 => self.commit(vec![any]),
                1 => self.commit(Vec::new()),
                _ => any,
            });
        };
        Some(match self.random.below(10) {
            0 if name != MAIN => return None,
            1 => any,
            2 => self.commit(vec![old, any]),
            3 => self.commit(Vec::new()),
            // Rewrite the last commit, or the last two of them as one.
            4 | 5 => self.commit(self.parents[&old].clone()),
            _ => {
                let next = self.commit(vec![old]);
                match self.random.below(3) {
                    0 => self.commit(vec![next]),
                    _ => next,
                }
            }
        })
    }

    /// Every object that Git reaches from `tip`, in object ID order.
    fn reachable(&self, tip: &str) -> Vec<String> {
        let args = ["rev-list", "--objects", "--no-object-names", tip];
        let objects = String::from_utf8(git(self.directory.path(), &args, b"")).unwrap();
        let objects = objects.lines().map(str::to_owned).collect::<BTreeSet<_>>();
        objects.into_iter().collect()
    }
}

/// A continued view must equal a fresh one, and its closures what Git reaches.
async fn assert_view(session: &Session, developer: &Developer, step: &str) {
    let view = session.open().await;
    let fresh = session.capture.git_view(LIMITS).await.unwrap();
    assert_eq!(view.refs(), fresh.refs(), "{step}");
    assert_eq!(view.peeled_refs(), fresh.peeled_refs(), "{step}");
    assert_eq!(
        view.visible_ref_transactions(),
        fresh.visible_ref_transactions(),
        "{step}"
    );
    assert_eq!(view.git_snapshot().unwrap(), fresh.git_snapshot().unwrap());
    assert_eq!(view.capsule_run_pointers(), fresh.capsule_run_pointers());
    assert_eq!(view.capsule_run_sources(), fresh.capsule_run_sources());
    let transactions = |view: &CapsuleRepositoryView| {
        let controls = view.capsule_controls().iter();
        controls
            .map(|control| control.transaction_id().to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(transactions(&view), transactions(&fresh), "{step}");
    let names = fresh.refs().keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        view.tip_bound_transitions(&names).await.unwrap(),
        fresh.tip_bound_transitions(&names).await.unwrap(),
        "{step}"
    );
    // The complete index applies every control in the view's own order.
    let index = view.git_visibility_index().await.unwrap().ref_closures();
    let proof = view.git_visibility().await.unwrap();
    for (name, tip) in fresh.refs() {
        assert_eq!(view.ref_capsule_count(name), fresh.ref_capsule_count(name));
        assert_eq!(
            view.ref_frontier_bytes(name),
            fresh.ref_frontier_bytes(name)
        );
        let expected = developer.reachable(tip);
        assert_eq!(index[name], expected, "{step}: {name}");
        let objects = proof.objects_in_ref(name).await.unwrap().unwrap();
        let objects = objects.iter().map(|oid| ObjectId::from(*oid).to_string());
        assert!(objects.eq(expected), "{step}: {name}");
    }
    assert_eq!(index.len(), names.len(), "{step}");
}

async fn random_pushes(seed: u64, steps: usize) {
    let names = [
        MAIN,
        "refs/heads/feature",
        "refs/heads/fix",
        "refs/heads/release",
        "refs/tags/v1",
        "refs/tags/v2",
    ];
    let mut developer = Developer::new(seed);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let mut tips = BTreeMap::new();
    for step in 0..steps {
        let step = format!("seed {seed}, step {step}");
        let mut updates = BTreeMap::new();
        for _ in 0..=developer.random.below(8) / 5 {
            let name = if tips.is_empty() {
                MAIN
            } else {
                developer.random.pick(&names)
            };
            let old = tips.get(name).copied();
            let new = if developer.commits.is_empty() {
                Some(developer.commit(Vec::new()))
            } else {
                developer.moved(name, old)
            };
            if new != old {
                let name = name.to_owned();
                updates.insert(name.clone(), RefUpdate { name, old, new });
            }
        }
        if updates.is_empty() {
            continue;
        }
        for update in updates.values() {
            match update.new {
                Some(new) => tips.insert(update.name.clone(), new),
                None => tips.remove(&update.name),
            };
        }
        let updates = updates.into_values().collect();
        session.push(developer.directory.path(), updates).await;
        let view = session.view.clone();
        assert_view(&session, &developer, &step).await;
        // Continue from views of different ages.
        session.view = view.filter(|_| developer.random.below(6) > 0);
        match developer.random.below(12) {
            0 => session.checkpoint().await,
            1 => {
                let root = session.capture.root_snapshot().clone();
                let head = root.record().root().head().to_owned();
                let next = developer.random.pick(&names[..4]);
                if next != head {
                    crab_write::capsule_protocol::retarget_head(&session.layout, root, &head, next)
                        .await
                        .unwrap();
                    session.capture = capture(&session.layout).await;
                }
            }
            _ => {}
        }
    }
    assert_view(&session, &developer, &format!("seed {seed}, end")).await;
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_continued_view_equals_a_fresh_one_and_git_itself() {
    let steps = setting("STEPS", 24);
    let first = setting("SEED", 1) as u64;
    let histories = (first..first + setting("SEEDS", 4) as u64)
        .map(|seed| tokio::spawn(random_pushes(seed, steps)))
        .collect::<Vec<_>>();
    for history in histories {
        history.await.unwrap();
    }
}

#[derive(Default)]
struct Reads(Mutex<Vec<(StorageOperation, u64)>>);

impl StorageObserver for Reads {
    fn started(&self, _operation: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        let read = (observation.operation, observation.bytes_read);
        self.0.lock().unwrap().push(read);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_reads_only_the_one_before_it() {
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 2_000, 1, 12);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let create = RefUpdate {
        name: MAIN.to_owned(),
        old: None,
        new: Some(base),
    };
    session.push(directory.path(), vec![create]).await;
    session.checkpoint().await;
    let mut old = base;
    for (push, new) in commits.into_iter().enumerate() {
        let name = MAIN.to_owned();
        let update = RefUpdate {
            name,
            old: Some(old),
            new: Some(new),
        };
        reads.0.lock().unwrap().clear();
        session.push(directory.path(), vec![update]).await;
        old = new;
        let mut read = std::mem::take(&mut *reads.0.lock().unwrap());
        read.retain(|(operation, _)| *operation != StorageOperation::Put);
        let bytes = read.iter().map(|(_, bytes)| bytes).sum::<u64>();
        // The first push after a checkpoint opens it. Others read the last leaf.
        assert!(
            push == 0 || (read.len() <= 3 && bytes < 8 * 1024),
            "push {push}: {read:?}"
        );
        let view = session.open().await;
        view.git_visibility().await.unwrap();
        // The new leaf's trailer, control pages and closure. Older leaves add nothing.
        let read = std::mem::take(&mut *reads.0.lock().unwrap());
        let bytes = read.iter().map(|(_, bytes)| bytes).sum::<u64>();
        assert!(read.len() <= 3 && bytes < 8 * 1024, "{read:?}");
        session.view = Some(view);
    }
    session.runtime.shutdown().await;
}

/// Run with `FILES`, `BRANCHES` and `PUSHES` to change the repository.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures push preparation; run it alone in release mode"]
async fn push_preparation_cost() {
    let files = setting("FILES", 20_000);
    let branches = setting("BRANCHES", 4);
    let pushes = setting("PUSHES", 300);
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), files, branches, pushes);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_verified_read_cache(VerifiedReadCache::new(64 * 1024 * 1024));
    let mut session = Session::new(store).await;
    let create = |name: String, new| RefUpdate {
        name,
        old: None,
        new: Some(new),
    };
    session
        .push(directory.path(), vec![create(MAIN.to_owned(), base)])
        .await;
    for branch in 0..branches {
        let name = format!("refs/heads/b{branch}");
        session
            .push(directory.path(), vec![create(name, base)])
            .await;
    }
    session.checkpoint().await;
    session.times = Times::default();
    let mut tips = vec![base; branches];
    for (push, commit) in commits.into_iter().enumerate() {
        let branch = push % branches;
        let update = RefUpdate {
            name: format!("refs/heads/b{branch}"),
            old: Some(tips[branch]),
            new: Some(commit),
        };
        session.push(directory.path(), vec![update]).await;
        tips[branch] = commit;
    }
    println!("{files} files, {branches} branches, last 50 of {pushes} pushes");
    session.times.report(50);
    session.runtime.shutdown().await;
}
